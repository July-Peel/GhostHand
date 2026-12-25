import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Activity, Check, Cpu, LoaderCircle, Plus, RefreshCw, Settings2, Wifi } from 'lucide-react'
import { ApiError, devicesKey, errorText } from '../api'
import type { Device, Session } from '../api'
import {
  formatEndpoint,
  isDeviceProbeEligibleClient,
  probeConfigKey,
  probeHostHistoryKey,
  probePresetsKey,
  probeSeriesKey,
  ProbeServerUnsupportedError,
  probeService,
  probeTargetHistoryKey,
  selectRepresentativeTarget,
} from '../services/probes'
import type { ProbeTarget, ProbeTargetMutationInput, ProbeWindowKey } from '../services/probes'
import { useProbeStore } from '../state/probeStore'
import { ProbeSwitch } from '../components/probe/ProbeSwitch'
import { TargetEditor } from '../components/probe/TargetEditor'
import { TargetTable } from '../components/probe/TargetTable'
import { TcpSummary } from '../components/probe/TcpSummary'
import { LossChart } from '../components/probe/LossChart'
import { MultiLatencyChart } from '../components/probe/MultiLatencyChart'
import { HostMetrics } from '../components/probe/HostMetrics'
import { LiquidTabs } from '../components/pin-ui/LiquidTabs'
import { settingsPath, useRouter } from '../app/router'

const VALID_WINDOWS = new Set<ProbeWindowKey>(['5m', '1h', '6h', '24h', '7d', '30d'])

export function ProbePage({ device, session }: { device: Device; session: Session }) {
  const { search, navigate, setSearchParams } = useRouter()
  const client = useQueryClient()
  const streamStatus = useProbeStore(s => s.streamStatus)
  const liveHost = useProbeStore(s => s.hostSnapshots[device.id] ?? null)

  const eligibility = isDeviceProbeEligibleClient(device)
  const [editorMode, setEditorMode] = useState<'closed' | 'create' | ProbeTarget>('closed')
  const [conflictBanner, setConflictBanner] = useState('')
  const [selectedPresetIds, setSelectedPresetIds] = useState<string[] | null>(null)
  const [lossHoverIdx, setLossHoverIdx] = useState<number | null>(null)

  const urlParams = useMemo(() => new URLSearchParams(search), [search])
  const urlTab = urlParams.get('tab')
  const tab: 'host' | 'latency' = urlTab === 'host' ? 'host' : 'latency'
  const urlTarget = urlParams.get('target')
  const rawWindow = urlParams.get('window') as ProbeWindowKey | null
  const windowKey: ProbeWindowKey = rawWindow && VALID_WINDOWS.has(rawWindow) ? rawWindow : '6h'

  // Reset editor & selection state when switching devices.
  useEffect(() => {
    setEditorMode('closed')
    setConflictBanner('')
    setSelectedPresetIds(null)
  }, [device.id])

  const configQuery = useQuery({
    queryKey: probeConfigKey(device.id),
    queryFn: ({ signal }) => probeService.getConfig(device.id, signal),
    enabled: eligibility.eligible,
    retry: false,
  })

  const presetsQuery = useQuery({
    queryKey: probePresetsKey,
    queryFn: ({ signal }) => probeService.listPresets(signal),
    enabled: eligibility.eligible,
    retry: false,
  })

  const config = configQuery.data
  const presets = presetsQuery.data ?? []

  // Derive currently bound global preset IDs from device targets.
  const boundPresetIds = useMemo(() => {
    if (!config) return []
    return config.targets
      .filter(t => t.retired_at === null && t.preset_id)
      .map(t => t.preset_id as string)
  }, [config])

  const activePresetIds = selectedPresetIds ?? boundPresetIds
  const bindingsDirty = useMemo(() => {
    if (selectedPresetIds === null) return false
    const a = new Set(boundPresetIds)
    const b = new Set(selectedPresetIds)
    if (a.size !== b.size) return true
    for (const id of a) {
      if (!b.has(id)) return true
    }
    return false
  }, [boundPresetIds, selectedPresetIds])

  const selectedTarget = useMemo(() => {
    if (!config || config.targets.length === 0) return null
    if (urlTarget) {
      const matched = config.targets.find(t => t.target_id === urlTarget)
      if (matched) return matched
    }
    return selectRepresentativeTarget(config.targets) ?? config.targets[0]
  }, [config, urlTarget])

  useEffect(() => {
    if (!config || !urlTarget) return
    if (!config.targets.some(t => t.target_id === urlTarget)) {
      setSearchParams(p => { p.delete('target') }, true)
    }
  }, [config, urlTarget, setSearchParams])

  const seriesQuery = useQuery({
    queryKey: probeSeriesKey(device.id, windowKey),
    queryFn: ({ signal }) => probeService.getDeviceSeries(device.id, windowKey, 'auto', signal),
    enabled: eligibility.eligible && tab === 'latency',
    retry: false,
  })

  const historyQuery = useQuery({
    queryKey: probeTargetHistoryKey(device.id, selectedTarget?.target_id ?? '', windowKey),
    queryFn: ({ signal }) => probeService.getTargetHistory(device.id, selectedTarget!.target_id, windowKey, 'auto', signal),
    enabled: eligibility.eligible && tab === 'latency' && Boolean(selectedTarget),
    retry: false,
  })

  const hostHistoryQuery = useQuery({
    queryKey: probeHostHistoryKey(device.id, windowKey),
    queryFn: ({ signal }) => probeService.getHostHistory(device.id, windowKey, 'auto', signal),
    enabled: eligibility.eligible && tab === 'host' && Boolean(config?.host_enabled),
    retry: false,
  })

  // Throttled live refresh when SSE deltas arrive.
  const targetId = selectedTarget?.target_id
  useEffect(() => {
    if (!eligibility.eligible) return
    let timer: number | undefined
    const unsubscribe = useProbeStore.subscribe((state, previous) => {
      if (state.deviceDeltaVersion[device.id] === previous.deviceDeltaVersion[device.id] || timer !== undefined) return
      timer = window.setTimeout(() => {
        timer = undefined
        void client.invalidateQueries({ queryKey: probeConfigKey(device.id) }, { cancelRefetch: false })
        if (tab === 'latency') {
          void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) }, { cancelRefetch: false })
          if (targetId) {
            void client.invalidateQueries({ queryKey: probeTargetHistoryKey(device.id, targetId, windowKey) }, { cancelRefetch: false })
          }
        } else if (tab === 'host') {
          void client.invalidateQueries({ queryKey: probeHostHistoryKey(device.id, windowKey) }, { cancelRefetch: false })
        }
      }, 1500)
    })
    return () => {
      unsubscribe()
      window.clearTimeout(timer)
    }
  }, [client, device.id, eligibility.eligible, targetId, tab, windowKey])

  function handleMutationError(err: unknown) {
    if (err instanceof ApiError && err.status === 409) {
      setConflictBanner('检测到配置版本冲突（409）：已有更新的配置提交。已重新读取最新配置，请核对后再保存。')
      setSelectedPresetIds(null)
      void client.invalidateQueries({ queryKey: probeConfigKey(device.id) })
    }
  }

  const updateConfig = useMutation({
    mutationFn: (payload: { enabled: boolean; host_enabled?: boolean }) =>
      probeService.updateConfig(
        device.id,
        { expected_revision: config?.revision ?? 0, ...payload },
        session.csrf_token,
      ),
    onSuccess: updated => {
      setConflictBanner('')
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: handleMutationError,
  })

  const syncBindings = useMutation({
    mutationFn: (presetIds: string[]) =>
      probeService.syncBindings(device.id, config?.revision ?? 0, presetIds, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      setSelectedPresetIds(null)
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: handleMutationError,
  })

  const createTarget = useMutation({
    mutationFn: (input: ProbeTargetMutationInput) => probeService.createTarget(device.id, input, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      setEditorMode('closed')
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: devicesKey })
      const newestId = updated.active_target_id ?? updated.targets.at(-1)?.target_id
      if (newestId) setSearchParams(p => { p.set('target', newestId) }, true)
    },
    onError: handleMutationError,
  })

  const updateTarget = useMutation({
    mutationFn: ({ targetId: tid, input }: { targetId: string; input: Partial<ProbeTargetMutationInput> & { expected_revision: number } }) =>
      probeService.updateTarget(device.id, tid, input, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      setEditorMode('closed')
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: handleMutationError,
  })

  const deleteTarget = useMutation({
    mutationFn: (target: ProbeTarget) =>
      probeService.deleteTarget(device.id, target.target_id, config?.revision ?? 0, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: handleMutationError,
  })

  const mutationBusy =
    updateConfig.isPending ||
    syncBindings.isPending ||
    createTarget.isPending ||
    updateTarget.isPending ||
    deleteTarget.isPending

  function togglePreset(presetId: string) {
    const current = new Set(activePresetIds)
    if (current.has(presetId)) current.delete(presetId)
    else current.add(presetId)
    setSelectedPresetIds(Array.from(current))
  }

  function changeTab(next: 'host' | 'latency') {
    setSearchParams(p => { p.set('tab', next) }, true)
  }

  if (!eligibility.eligible) {
    return (
      <div className="page-scroll">
        <div className="page-container">
          <header className="page-header-card">
            <div>
              <h1>网络探针 · {device.name}</h1>
              <p className="settings-hint">{eligibility.reason}</p>
            </div>
          </header>
          <section className="page-section-card">
            <p className="probe-empty-note">
              {device.ssh_managed
                ? 'SSH 接入不支持探针（禁止通过 SSH Shell 或中转机代采）。'
                : eligibility.reason}
            </p>
          </section>
        </div>
      </div>
    )
  }

  if (configQuery.error instanceof ProbeServerUnsupportedError) {
    return (
      <div className="page-scroll">
        <div className="page-container">
          <header className="page-header-card">
            <div>
              <h1>网络探针 · {device.name}</h1>
              <p className="settings-hint">当前服务端版本未提供探针接口。</p>
            </div>
          </header>
          <section className="page-section-card">
            <p className="probe-empty-note">升级至 GhostHand 2.0 Rust 服务端后即可在此配置设备侧 TCPing 监测目标与历史趋势。</p>
          </section>
        </div>
      </div>
    )
  }

  return (
    <div className="page-scroll">
      <div className="page-container">
        <header className="page-header-card">
          <div>
            <h1>网络探针 · {device.name}</h1>
            <p className="settings-hint">
              可从服务端全局 TCPing 地址库一键勾选监测点，也支持为本设备单独添加自定义 TCPing 目标。
              {streamStatus === 'reconnecting' && <span className="stat-warn"> · <Wifi size={12} /> 实时流重新连接中…</span>}
            </p>
          </div>
          <div className="page-header-actions">
            <button
              type="button"
              className="secondary-button"
              onClick={() => navigate(settingsPath('probe'))}
            >
              <Settings2 size={14} aria-hidden="true" /> 全局 TCPing 库
            </button>
            <button
              type="button"
              className="secondary-button"
              onClick={() => {
                void configQuery.refetch()
                void seriesQuery.refetch()
              }}
              disabled={configQuery.isFetching || seriesQuery.isFetching}
            >
              <RefreshCw size={14} className={configQuery.isFetching ? 'spin' : undefined} aria-hidden="true" /> 刷新
            </button>
            <button
              type="button"
              className="primary-button"
              disabled={!config || mutationBusy}
              onClick={() => setEditorMode(editorMode === 'create' ? 'closed' : 'create')}
            >
              <Plus size={15} aria-hidden="true" /> 自定义目标
            </button>
          </div>
        </header>

        {conflictBanner && <div className="route-notice-banner is-warn" role="alert">{conflictBanner}</div>}
        {configQuery.isPending && <p className="centered-state" role="status"><LoaderCircle size={18} className="spin" /> 正在加载探针配置…</p>}
        {configQuery.isError && !(configQuery.error instanceof ProbeServerUnsupportedError) && (
          <div className="page-section-card" role="alert">
            <p className="inline-error">{errorText(configQuery.error)}</p>
          </div>
        )}

        {config && (
          <>
            <div className="page-section-card">
              <ProbeSwitch
                enabled={config.enabled}
                hostEnabled={config.host_enabled}
                hostSupported={config.host_supported}
                syncStage={config.sync_stage}
                revision={config.revision}
                appliedRevision={config.applied_revision}
                pending={updateConfig.isPending}
                onToggleEnabled={enabled => updateConfig.mutate({
                  enabled,
                  // 首次开启节点探针且设备支持主机采样时，顺手联动打开资源采样，让首页卡片完整显示状态。
                  host_enabled: enabled && config.host_supported && !config.enabled ? true : config.host_enabled,
                })}
                onToggleHost={host_enabled => updateConfig.mutate({ enabled: config.enabled, host_enabled })}
              />

              {/* 全局 TCPing 地址库勾选区 */}
              <div className="preset-picker-panel">
                <div className="preset-picker-head">
                  <div>
                    <strong>选择全局 TCPing 监测地址</strong>
                    <span className="settings-hint">勾选后点击保存即下发至本节点探测（单设备最多 8 个活跃目标）</span>
                  </div>
                  <div className="preset-picker-actions">
                    {bindingsDirty && (
                      <>
                        <button
                          type="button"
                          className="secondary-button"
                          disabled={mutationBusy}
                          onClick={() => setSelectedPresetIds(null)}
                        >
                          撤销
                        </button>
                        <button
                          type="button"
                          className="primary-button"
                          disabled={mutationBusy}
                          onClick={() => syncBindings.mutate(activePresetIds)}
                        >
                          <Check size={14} aria-hidden="true" /> {syncBindings.isPending ? '下发中…' : '保存勾选'}
                        </button>
                      </>
                    )}
                  </div>
                </div>

                {syncBindings.isError && (
                  <p className="inline-error" role="alert">{errorText(syncBindings.error)}</p>
                )}

                {presets.length === 0 ? (
                  <p className="preset-picker-empty">
                    全局 TCPing 地址库暂无条目。
                    <button type="button" className="text-button" onClick={() => navigate(settingsPath('probe'))}>
                      前往系统设置添加
                    </button>
                    ，或点击右上角「自定义目标」单独添加。
                  </p>
                ) : (
                  <div className="preset-picker-grid">
                    {presets.map(preset => {
                      const checked = activePresetIds.includes(preset.preset_id)
                      return (
                        <label
                          key={preset.preset_id}
                          className={'preset-pick-chip' + (checked ? ' is-checked' : '')}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={mutationBusy}
                            onChange={() => togglePreset(preset.preset_id)}
                          />
                          <span className="preset-color-dot" style={{ backgroundColor: preset.color }} />
                          <span className="preset-pick-text">
                            <strong>{preset.label}</strong>
                            <small>{formatEndpoint(preset.host, preset.port)}</small>
                          </span>
                        </label>
                      )
                    })}
                  </div>
                )}
              </div>

              {editorMode !== 'closed' && (
                <TargetEditor
                  initial={editorMode === 'create' ? undefined : editorMode}
                  expectedRevision={config.revision}
                  pending={createTarget.isPending || updateTarget.isPending}
                  error={
                    createTarget.isError ? errorText(createTarget.error)
                      : updateTarget.isError ? errorText(updateTarget.error) : null
                  }
                  onCancel={() => setEditorMode('closed')}
                  onSubmit={input => {
                    if (editorMode === 'create') {
                      createTarget.mutate(input)
                    } else {
                      updateTarget.mutate({ targetId: editorMode.target_id, input })
                    }
                  }}
                />
              )}
            </div>

            <LiquidTabs
              ariaLabel="探针视图切换"
              value={tab}
              onChange={changeTab}
              tabs={[
                { value: 'host', label: '资源', icon: <Cpu size={15} aria-hidden="true" /> },
                { value: 'latency', label: '网络延迟', icon: <Activity size={15} aria-hidden="true" /> },
              ]}
            >
              {tab === 'latency' && (
                <div className="probe-tab-stack">
                  <section className="page-section-card">
                    {seriesQuery.isPending && (
                      <p className="probe-empty-note" role="status">
                        <LoaderCircle size={15} className="spin" /> 正在加载多目标延迟曲线…
                      </p>
                    )}
                    {seriesQuery.isError && (
                      <p className="inline-error" role="alert">{errorText(seriesQuery.error)}</p>
                    )}
                    {seriesQuery.data && (
                      <MultiLatencyChart
                        data={seriesQuery.data}
                        windowKey={windowKey}
                        initialFocusTargetId={urlTarget}
                        onChangeWindow={w => setSearchParams(p => { p.set('window', w) }, true)}
                      />
                    )}
                  </section>

                  <section className="page-section-card">
                    <h2>本设备监测目标明细</h2>
                    <TargetTable
                      targets={config.targets}
                      selectedTargetId={selectedTarget?.target_id ?? null}
                      busy={mutationBusy}
                      onSelect={tid => setSearchParams(p => { p.set('target', tid) }, true)}
                      onEdit={target => setEditorMode(target)}
                      onToggleEnabled={target => updateTarget.mutate({
                        targetId: target.target_id,
                        input: { expected_revision: config.revision, enabled: !target.enabled },
                      })}
                      onRetire={target => {
                        if (window.confirm(`确定退役监测目标「${target.label}」吗？设备将停止调度，但历史记录会保留至过期。`)) {
                          deleteTarget.mutate(target)
                        }
                      }}
                    />
                  </section>

                  {selectedTarget && (
                    <section className="page-section-card" key={`${device.id}::${selectedTarget.target_id}`}>
                      <div className="probe-selected-header">
                        <div>
                          <h2>{selectedTarget.label} · 详细统计</h2>
                          <p className="settings-hint">
                            {selectedTarget.preset_id ? '来自全局 TCPing 库' : '单设备自定义目标'}
                            {' · '}端点 <code>{formatEndpoint(selectedTarget.host, selectedTarget.port)}</code>
                            {' · '}周期 {Math.round(selectedTarget.interval_ms / 1000)}s · 超时 {selectedTarget.timeout_ms}ms
                          </p>
                        </div>
                      </div>

                      <TcpSummary
                        stats={historyQuery.data?.summary ?? selectedTarget.stats_5m}
                        fullRawWindow={historyQuery.data?.full_raw_window ?? windowKey === '5m'}
                        stale={config.status === 'stale'}
                      />

                      {historyQuery.data && (
                        <LossChart
                          points={historyQuery.data.points}
                          from={historyQuery.data.from}
                          to={historyQuery.data.to}
                          step={historyQuery.data.step}
                          stepMs={historyQuery.data.step_ms}
                          activeIndex={lossHoverIdx}
                          onHoverIndex={setLossHoverIdx}
                        />
                      )}
                    </section>
                  )}
                </div>
              )}

              {tab === 'host' && (
                <HostMetrics
                  hostEnabled={config.host_enabled}
                  hostSupported={config.host_supported}
                  latest={[liveHost, config.latest_host]
                    .filter(sample => sample?.revision === config.revision)
                    .sort((a, b) => (b?.received_at ?? 0) - (a?.received_at ?? 0))[0] ?? null}
                  history={hostHistoryQuery.data ?? null}
                />
              )}
            </LiquidTabs>
          </>
        )}
      </div>
    </div>
  )
}
