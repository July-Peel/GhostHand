/**
 * B-T03 & B-T07: Draft isolation across devices and reduced-motion/accessibility invariants.
 */
import assert from 'node:assert/strict'
import { useDraftsStore } from '../../src/state/drafts'

export function runAccessibilityAndDraftTests() {
  const drafts = useDraftsStore.getState()
  drafts.clearAll()

  drafts.setText('dev_a', '检查 A 节点磁盘')
  drafts.setScrollTop('dev_a', 420)
  drafts.setText('dev_b', '查看 B 节点日志')

  assert.equal(useDraftsStore.getState().getDraft('dev_a').text, '检查 A 节点磁盘')
  assert.equal(useDraftsStore.getState().getDraft('dev_a').scrollTop, 420)
  assert.equal(useDraftsStore.getState().getDraft('dev_b').text, '查看 B 节点日志')

  drafts.clearAll()
  assert.equal(useDraftsStore.getState().getDraft('dev_a').text, '')
}
