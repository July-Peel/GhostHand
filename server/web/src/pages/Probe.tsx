import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Activity, Check, Cpu, Plus, RefreshCw, Settings2, Wifi, X } from 'lucide-react'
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
  probeTrafficCalendarKey,
  selectRepresentativeTarget,
} from '../services/probes'
import type { DeviceProbeDetail, ProbeTarget, ProbeTargetMutationInput, ProbeWindowKey } from '../services/probes'
import { useProbeStore } from '../state/probeStore'
import { ProbeSwitch } from '../components/probe/ProbeSwitch'
import { TargetEditor } from '../components/probe/TargetEditor'
import { TargetTable } from '../components/probe/TargetTable'
import { TcpSummary } from '../components/probe/TcpSummary'
import { LossChart } from '../components/probe/LossChart'
import { MultiLatencyChart } from '../components/probe/MultiLatencyChart'
import { HostMetrics } from '../components/probe/HostMetrics'
import { TrafficCalendar } from '../components/probe/TrafficCalendar'
import { settingsPath, useRouter } from '../app/router'
import { notifications } from '../ui/Toast'
import { MfAlert, MfBadge, MfButton, MfModal, MfSpinner } from '../ui/Primitives'

const VALID_WINDOWS = new Set<ProbeWindowKey>(['5m', '1h', '6h', '24h', '7d', '30d'])

export function ProbePage({ device, session }: { device: Device; session: Session }) {
  const { search, navigate, setSearchParams } = useRouter()
  const client = useQueryClient()
  const streamStatus = useProbeStore(s => s.streamStatus)
  const liveHost = useProbeStore(s => s.hostSnapshots[device.id] ?? null)

  const eligibility = isDeviceProbeEligibleClient(device)
  const [editorMode, setEditorMode] = useState<'closed' | 'create' | ProbeTarget>('closed')
  const [deletingTarget, setDeletingTarget] = useState<ProbeTarget | null>(null)
  const [conflictBanner, setConflictBanner] = useState('')
  const [selectedPresetIds, setSelectedPresetIds] = useState<string[] | null>(null)

  const urlParams = useMemo(() => new URLSearchParams(search), [search])
  const urlTab = urlParams.get('tab')
  const tab: 'host' | 'latency' = urlTab === 'host' ? 'host' : 'latency'
  const urlTarget = urlParams.get('target')
  const rawWindow = urlParams.get('window') as ProbeWindowKey | null
  const windowKey: ProbeWindowKey = rawWindow && VALID_WINDOWS.has(rawWindow) ? rawWindow : '6h'

  useEffect(() => {
    setEditorMode('closed')
    setDeletingTarget(null)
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

  const activeTargets = useMemo(() => {
    if (!config) return []
    return config.targets.filter(t => t.retired_at === null)
  }, [config])

  const boundPresetIds = useMemo(() => {
    return activeTargets
      .filter(t => t.preset_id)
      .map(t => t.preset_id as string)
  }, [activeTargets])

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
    if (activeTargets.length === 0) return null
    if (urlTarget) {
      const matched = activeTargets.find(t => t.target_id === urlTarget)
      if (matched) return matched
    }
    return selectRepresentativeTarget(activeTargets) ?? activeTargets[0]
  }, [activeTargets, urlTarget])

  useEffect(() => {
    if (!config || !urlTarget) return
    if (!activeTargets.some(t => t.target_id === urlTarget)) {
      setSearchParams(p => { p.delete('target') }, true)
    }
  }, [config, activeTargets, urlTarget, setSearchParams])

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
        void client.invalidateQueries({ queryKey: probeTrafficCalendarKey(device.id, 'current') }, { cancelRefetch: false })
      }, 1500)
    })
    return () => {
      unsubscribe()
      window.clearTimeout(timer)
    }
  }, [client, device.id, eligibility.eligible, targetId, tab, windowKey])

  function handleMutationError(err: unknown) {
    if (err instanceof ApiError && err.status === 409) {
      setConflictBanner('配置版本冲突（409），已刷新最新配置，请核对后重试。')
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
      notifications.show({ message: '已下发监测目标', color: 'teal' })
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
      notifications.show({ message: '已添加自定义目标', color: 'teal' })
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
    onSuccess: (updated, vars) => {
      setConflictBanner('')
      setEditorMode('closed')
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: devicesKey })
      if (updated.active_target_id && updated.active_target_id !== vars.targetId && urlTarget === vars.targetId) {
        setSearchParams(p => { p.set('target', updated.active_target_id!) }, true)
      }
    },
    onError: handleMutationError,
  })

  const deleteTarget = useMutation({
    mutationFn: (target: ProbeTarget) =>
      probeService.deleteTarget(device.id, target.target_id, config?.revision ?? 0, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      setDeletingTarget(null)
      client.setQueryData(probeConfigKey(device.id), updated)
      notifications.show({ message: '目标已删除', color: 'teal' })
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: err => {
      setDeletingTarget(null)
      handleMutationError(err)
    },
  })

  const reorderTargets = useMutation({
    mutationFn: (targetIds: string[]) =>
      probeService.reorderTargets(device.id, targetIds, session.csrf_token),
    onMutate: async targetIds => {
      const key = probeConfigKey(device.id)
      await client.cancelQueries({ queryKey: key })
      const previous = client.getQueryData<DeviceProbeDetail>(key)
      if (previous) {
        const byId = new Map(previous.targets.map(t => [t.target_id, t]))
        const ordered: ProbeTarget[] = []
        const seen = new Set<string>()
        for (const id of targetIds) {
          const item = byId.get(id)
          if (item && !seen.has(id)) {
            seen.add(id)
            ordered.push(item)
          }
        }
        for (const t of previous.targets) {
          if (!seen.has(t.target_id)) ordered.push(t)
        }
        client.setQueryData<DeviceProbeDetail>(key, {
          ...previous,
          targets: ordered.map((t, idx) => ({ ...t, sort_order: idx })),
        })
      }
      return { previous }
    },
    onSuccess: updated => {
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: (err, _targetIds, ctx) => {
      if (ctx?.previous) {
        client.setQueryData(probeConfigKey(device.id), ctx.previous)
      }
      notifications.show({ message: errorText(err), color: 'red' })
    },
  })

  const mutationBusy =
    updateConfig.isPending ||
    syncBindings.isPending ||
    createTarget.isPending ||
    updateTarget.isPending ||
    deleteTarget.isPending ||
    reorderTargets.isPending

  function togglePreset(presetId: string) {
    const current = new Set(activePresetIds)
    if (current.has(presetId)) current.delete(presetId)
    else current.add(presetId)
    setSelectedPresetIds(Array.from(current))
  }

  if (!eligibility.eligible) {
    return (
      <div className="h-full overflow-y-auto">
        <div className="mx-auto max-w-[1140px] px-4 sm:px-7 py-6">
          <div className="mf-card text-[13.5px]" style={{ color: 'var(--mf-muted)' }}>
            {eligibility.reason}
          </div>
        </div>
      </div>
    )
  }

  if (configQuery.error instanceof ProbeServerUnsupportedError) {
    return (
      <div className="h-full overflow-y-auto">
        <div className="mx-auto max-w-[1140px] px-4 sm:px-7 py-6">
          <div className="mf-card text-[13.5px]" style={{ color: 'var(--mf-muted)' }}>
            当前服务端未提供探针接口
          </div>
        </div>
      </div>
    )
  }

  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto max-w-[1480px] px-4 sm:px-7 py-5 sm:py-6 flex flex-col gap-4">
        <div className="flex items-center justify-between flex-wrap gap-3">
          <div className="flex items-center gap-2.5 flex-wrap">
            <h1 className="m-0 text-[20px] font-bold tracking-[-0.3px]" style={{ color: 'var(--mf-ink)' }}>
              {device.name} · 探针
            </h1>
            {streamStatus === 'reconnecting' && (
              <MfBadge size="sm" tone="warn">
                <Wifi size={11} /> 重连中
              </MfBadge>
            )}
          </div>
          <div className="flex items-center gap-2 flex-wrap">
            <MfButton
              size="sm"
              leftIcon={<Settings2 size={14} />}
              onClick={() => navigate(settingsPath('probe'))}
            >
              全局目标库
            </MfButton>
            <MfButton
              size="sm"
              leftIcon={<RefreshCw size={14} />}
              loading={configQuery.isFetching || seriesQuery.isFetching}
              onClick={() => {
                void configQuery.refetch()
                void seriesQuery.refetch()
              }}
            >
              刷新
            </MfButton>
            <MfButton
              size="sm"
              variant="primary"
              leftIcon={<Plus size={14} />}
              disabled={!config || mutationBusy}
              onClick={() => setEditorMode(editorMode === 'create' ? 'closed' : 'create')}
            >
              自定义目标
            </MfButton>
          </div>
        </div>

        {conflictBanner && (
          <MfAlert tone="warn">
            <div className="flex items-center justify-between gap-2">
              <span>{conflictBanner}</span>
              <button
                type="button"
                className="mf-icon-btn sm ghost"
                aria-label="关闭提示"
                onClick={() => setConflictBanner('')}
              >
                <X size={14} />
              </button>
            </div>
          </MfAlert>
        )}

        {configQuery.isPending && (
          <div className="py-12 flex items-center justify-center">
            <MfSpinner size={22} />
          </div>
        )}

        {configQuery.isError && !(configQuery.error instanceof ProbeServerUnsupportedError) && (
          <MfAlert tone="danger">{errorText(configQuery.error)}</MfAlert>
        )}

        {config && (
          <>
            <div className="mf-card flex flex-col gap-4">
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
                  host_enabled: enabled && config.host_supported && !config.enabled ? true : config.host_enabled,
                })}
                onToggleHost={host_enabled => updateConfig.mutate({ enabled: config.enabled, host_enabled })}
              />

              <div className="border-t" style={{ borderColor: 'var(--mf-border)' }} />

              <div className="flex flex-col gap-2.5">
                <div className="flex items-center justify-between flex-wrap gap-2">
                  <div className="text-[12.5px] font-semibold" style={{ color: 'var(--mf-muted)' }}>
                    全局 TCPing 目标（最多 8 个）
                  </div>
                  {bindingsDirty && (
                    <div className="flex items-center gap-1.5">
                      <MfButton
                        size="xs"
                        disabled={mutationBusy}
                        onClick={() => setSelectedPresetIds(null)}
                      >
                        撤销
                      </MfButton>
                      <MfButton
                        size="xs"
                        variant="primary"
                        leftIcon={<Check size={12} />}
                        loading={syncBindings.isPending}
                        disabled={mutationBusy}
                        onClick={() => syncBindings.mutate(activePresetIds)}
                      >
                        保存下发
                      </MfButton>
                    </div>
                  )}
                </div>

                {syncBindings.isError && (
                  <MfAlert tone="danger">{errorText(syncBindings.error)}</MfAlert>
                )}

                {presets.length === 0 ? (
                  <div className="flex items-center gap-2">
                    <span className="text-[12.5px]" style={{ color: 'var(--mf-muted)' }}>暂无全局目标</span>
                    <MfButton size="xs" variant="ghost" onClick={() => navigate(settingsPath('probe'))}>
                      去添加
                    </MfButton>
                  </div>
                ) : (
                  <div className="grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-2">
                    {presets.map(preset => {
                      const checked = activePresetIds.includes(preset.preset_id)
                      return (
                        <button
                          key={preset.preset_id}
                          type="button"
                          disabled={mutationBusy}
                          onClick={() => !mutationBusy && togglePreset(preset.preset_id)}
                          className="text-left rounded-[11px] border px-3 py-2.5 flex items-center gap-2.5 transition-colors cursor-pointer disabled:opacity-55 disabled:cursor-not-allowed"
                          style={{
                            borderColor: checked ? 'var(--mf-accent)' : 'var(--mf-border)',
                            background: checked ? 'var(--mf-info-bg)' : 'var(--mf-card-subtle)',
                          }}
                        >
                          <span
                            className="w-4 h-4 rounded-[5px] border flex items-center justify-center flex-none transition-colors"
                            style={{
                              borderColor: checked ? 'var(--mf-accent)' : 'var(--mf-border-strong)',
                              background: checked ? 'var(--mf-accent)' : 'var(--mf-card)',
                              color: '#ffffff',
                            }}
                          >
                            {checked && <Check size={11} strokeWidth={3} />}
                          </span>
                          <span
                            className="inline-block w-2 h-2 rounded-full flex-none"
                            style={{ background: preset.color }}
                          />
                          <div className="min-w-0 flex-1">
                            <div className="text-[12.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
                              {preset.label}
                            </div>
                            <div className="text-[11px] truncate" style={{ color: 'var(--mf-muted)' }}>
                              {formatEndpoint(preset.host, preset.port)}
                            </div>
                          </div>
                        </button>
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
                    if (editorMode === 'create') createTarget.mutate(input)
                    else updateTarget.mutate({ targetId: editorMode.target_id, input })
                  }}
                />
              )}
            </div>

            <div className="flex flex-col gap-4">
              <div className="overflow-x-auto">
                <div className="mf-tabs" role="tablist">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={tab === 'latency'}
                    className={`mf-tab-btn ${tab === 'latency' ? 'is-active' : ''}`}
                    onClick={() => setSearchParams(p => { p.set('tab', 'latency') }, true)}
                  >
                    <Activity size={14} />
                    网络延迟
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={tab === 'host'}
                    className={`mf-tab-btn ${tab === 'host' ? 'is-active' : ''}`}
                    onClick={() => setSearchParams(p => { p.set('tab', 'host') }, true)}
                  >
                    <Cpu size={14} />
                    主机资源
                  </button>
                </div>
              </div>

              {tab === 'latency' ? (
                <div className="flex flex-col gap-4">
                  <div className="mf-card">
                    {seriesQuery.isPending && (
                      <div className="py-12 flex items-center justify-center">
                        <MfSpinner size={22} />
                      </div>
                    )}
                    {seriesQuery.isError && (
                      <MfAlert tone="danger">{errorText(seriesQuery.error)}</MfAlert>
                    )}
                    {seriesQuery.data && (
                      <MultiLatencyChart
                        data={seriesQuery.data}
                        windowKey={windowKey}
                        initialFocusTargetId={urlTarget}
                        onChangeWindow={w => setSearchParams(p => { p.set('window', w) }, true)}
                      />
                    )}
                  </div>

                  <div className="mf-card flex flex-col gap-3">
                    <div className="flex items-center justify-between flex-wrap gap-2">
                      <h2 className="m-0 text-[15px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                        监测目标
                      </h2>
                      {activeTargets.length > 1 && (
                        <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
                          拖拽可调整顺序，设备主页展示前 3 个启用的探针
                        </span>
                      )}
                    </div>
                    <TargetTable
                      targets={activeTargets}
                      selectedTargetId={selectedTarget?.target_id ?? null}
                      busy={mutationBusy}
                      onSelect={tid => setSearchParams(p => { p.set('target', tid) }, true)}
                      onEdit={target => setEditorMode(target)}
                      onToggleEnabled={target => updateTarget.mutate({
                        targetId: target.target_id,
                        input: { expected_revision: config.revision, enabled: !target.enabled },
                      })}
                      onDelete={target => setDeletingTarget(target)}
                      onReorder={targetIds => reorderTargets.mutate(targetIds)}
                    />
                  </div>

                  {selectedTarget && (
                    <div className="mf-card flex flex-col gap-4" key={`${device.id}::${selectedTarget.target_id}`}>
                      <div className="flex items-center justify-between flex-wrap gap-2">
                        <div className="flex items-center gap-2 flex-wrap">
                          <h2 className="m-0 text-[15px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                            {selectedTarget.label}
                          </h2>
                          <code
                            className="text-[12px] px-1.5 py-0.5 rounded-[6px]"
                            style={{ fontFamily: 'var(--mf-mono)', background: 'var(--mf-card-subtle)', color: 'var(--mf-ink)' }}
                          >
                            {formatEndpoint(selectedTarget.host, selectedTarget.port)}
                          </code>
                        </div>
                        <span className="text-[12px] tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                          周期 {Math.round(selectedTarget.interval_ms / 1000)}s · 超时 {selectedTarget.timeout_ms}ms
                        </span>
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
                        />
                      )}
                    </div>
                  )}
                </div>
              ) : (
                <HostMetrics
                  hostEnabled={config.host_enabled}
                  hostSupported={config.host_supported}
                  latest={[liveHost, config.latest_host]
                    .filter(sample => sample?.revision === config.revision)
                    .sort((a, b) => (b?.received_at ?? 0) - (a?.received_at ?? 0))[0] ?? null}
                  history={hostHistoryQuery.data ?? null}
                />
              )}
            </div>

            {config.host_supported && (
              <TrafficCalendar deviceId={device.id} enabled={eligibility.eligible && config.host_supported} />
            )}
          </>
        )}
      </div>

      <MfModal
        opened={Boolean(deletingTarget)}
        onClose={() => !deleteTarget.isPending && setDeletingTarget(null)}
        title={deletingTarget ? `删除目标「${deletingTarget.label}」` : ''}
        size="sm"
      >
        {deletingTarget && (
          <div className="flex flex-col gap-4">
            <div className="text-[13.5px]" style={{ color: 'var(--mf-ink)' }}>
              设备将停止探测此目标，并立即删除其历史记录。
            </div>
            <div className="flex items-center justify-end gap-2">
              <MfButton
                size="sm"
                disabled={deleteTarget.isPending}
                onClick={() => setDeletingTarget(null)}
              >
                取消
              </MfButton>
              <MfButton
                size="sm"
                variant="danger-solid"
                loading={deleteTarget.isPending}
                onClick={() => deleteTarget.mutate(deletingTarget)}
              >
                确认删除
              </MfButton>
            </div>
          </div>
        )}
      </MfModal>
    </div>
  )
}
