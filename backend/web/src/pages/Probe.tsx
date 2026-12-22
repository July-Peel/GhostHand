import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Activity, Cpu, LoaderCircle, Plus, RefreshCw, Wifi } from 'lucide-react'
import { ApiError, devicesKey, errorText } from '../api'
import type { Device, Session } from '../api'
import {
  isDeviceProbeEligibleClient,
  probeConfigKey,
  probeHostHistoryKey,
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
import { HistoryChart } from '../components/probe/HistoryChart'
import { HostMetrics } from '../components/probe/HostMetrics'
import { useRouter } from '../app/router'

const VALID_WINDOWS = new Set<ProbeWindowKey>(['5m', '1h', '24h', '7d', '30d'])

export function ProbePage({ device, session }: { device: Device; session: Session }) {
  const { search, setSearchParams } = useRouter()
  const client = useQueryClient()
  const streamStatus = useProbeStore(s => s.streamStatus)
  const liveHost = useProbeStore(s => s.hostSnapshots[device.id] ?? null)

  const eligibility = isDeviceProbeEligibleClient(device)
  const [tab, setTab] = useState<'network' | 'host'>('network')
  const [editorMode, setEditorMode] = useState<'closed' | 'create' | ProbeTarget>('closed')
  const [conflictBanner, setConflictBanner] = useState('')

  const urlParams = useMemo(() => new URLSearchParams(search), [search])
  const urlTarget = urlParams.get('target')
  const rawWindow = urlParams.get('window') as ProbeWindowKey | null
  const windowKey: ProbeWindowKey = rawWindow && VALID_WINDOWS.has(rawWindow) ? rawWindow : '5m'

  // Reset editor and stale device-specific target selection on device switch (Stage 2 B02.1 #4).
  useEffect(() => {
    setEditorMode('closed')
    setConflictBanner('')
  }, [device.id])

  const configQuery = useQuery({
    queryKey: probeConfigKey(device.id),
    queryFn: ({ signal }) => probeService.getConfig(device.id, signal),
    enabled: eligibility.eligible,
    retry: false,
  })

  const config = configQuery.data

  const selectedTarget = useMemo(() => {
    if (!config || config.targets.length === 0) return null
    if (urlTarget) {
      const matched = config.targets.find(t => t.target_id === urlTarget)
      if (matched) return matched
    }
    return selectRepresentativeTarget(config.targets) ?? config.targets[0]
  }, [config, urlTarget])

  // Clear invalid target query param if it doesn't belong to the current device.
  useEffect(() => {
    if (!config || !urlTarget) return
    if (!config.targets.some(t => t.target_id === urlTarget)) {
      setSearchParams(p => { p.delete('target') }, true)
    }
  }, [config, urlTarget, setSearchParams])

  const historyQuery = useQuery({
    queryKey: probeTargetHistoryKey(device.id, selectedTarget?.target_id ?? '', windowKey),
    queryFn: ({ signal }) => probeService.getTargetHistory(device.id, selectedTarget!.target_id, windowKey, 'auto', signal),
    enabled: eligibility.eligible && tab === 'network' && Boolean(selectedTarget),
    retry: false,
  })

  const hostHistoryQuery = useQuery({
    queryKey: probeHostHistoryKey(device.id, windowKey),
    queryFn: ({ signal }) => probeService.getHostHistory(device.id, windowKey, 'auto', signal),
    enabled: eligibility.eligible && tab === 'host' && Boolean(config?.host_enabled),
    retry: false,
  })

  // Throttle from the first update. A trailing debounce never fires under
  // continuous samples, and depending on a refetched target causes a loop.
  const targetId = selectedTarget?.target_id
  useEffect(() => {
    if (!eligibility.eligible) return
    let timer: number | undefined
    const unsubscribe = useProbeStore.subscribe((state, previous) => {
      if (state.deviceDeltaVersion[device.id] === previous.deviceDeltaVersion[device.id] || timer !== undefined) return
      timer = window.setTimeout(() => {
        timer = undefined
        void client.invalidateQueries({ queryKey: probeConfigKey(device.id) }, { cancelRefetch: false })
        if (tab === 'network' && targetId) {
          void client.invalidateQueries({ queryKey: probeTargetHistoryKey(device.id, targetId, windowKey) }, { cancelRefetch: false })
        } else if (tab === 'host') {
          void client.invalidateQueries({ queryKey: probeHostHistoryKey(device.id, windowKey) }, { cancelRefetch: false })
        }
      }, 1000)
    })
    return () => {
      unsubscribe()
      window.clearTimeout(timer)
    }
  }, [client, device.id, eligibility.eligible, targetId, tab, windowKey])

  function handleMutationError(err: unknown) {
    if (err instanceof ApiError && err.status === 409) {
      setConflictBanner('检测到配置版本冲突（409）：已有更新的配置提交。已重新读取最新配置，请核对后再保存。')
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

  const createTarget = useMutation({
    mutationFn: (input: ProbeTargetMutationInput) => probeService.createTarget(device.id, input, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      setEditorMode('closed')
      client.setQueryData(probeConfigKey(device.id), updated)
      void client.invalidateQueries({ queryKey: devicesKey })
      const newestId = updated.active_target_id ?? updated.targets.at(-1)?.target_id
      if (newestId) setSearchParams(p => { p.set('target', newestId) }, true)
    },
    onError: handleMutationError,
  })

  const updateTarget = useMutation({
    mutationFn: ({ targetId, input }: { targetId: string; input: Partial<ProbeTargetMutationInput> & { expected_revision: number } }) =>
      probeService.updateTarget(device.id, targetId, input, session.csrf_token),
    onSuccess: updated => {
      setConflictBanner('')
      setEditorMode('closed')
      client.setQueryData(probeConfigKey(device.id), updated)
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
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: handleMutationError,
  })

  const mutationBusy = updateConfig.isPending || createTarget.isPending || updateTarget.isPending || deleteTarget.isPending

  // Gate 1: Ineligible device (SSH / Demo / Revoked / Legacy Core) — zero probe requests issued!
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

  // Gate 2: Legacy Go Server without 2.0 probe API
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
              由设备所在网络发起 TCP 建连测量，每条监测目标独立统计延迟、超时率与故障分布。
              {streamStatus === 'reconnecting' && <span className="stat-warn"> · <Wifi size={12} /> 实时流重新连接中…</span>}
            </p>
          </div>
          <div className="page-header-actions">
            <button
              type="button"
              className="secondary-button"
              onClick={() => void configQuery.refetch()}
              disabled={configQuery.isFetching}
            >
              <RefreshCw size={14} className={configQuery.isFetching ? 'spin' : undefined} aria-hidden="true" /> 刷新
            </button>
            <button
              type="button"
              className="primary-button"
              disabled={!config || mutationBusy}
              onClick={() => setEditorMode(editorMode === 'create' ? 'closed' : 'create')}
            >
              <Plus size={15} aria-hidden="true" /> 添加监测目标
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
                onToggleEnabled={enabled => updateConfig.mutate({ enabled })}
                onToggleHost={host_enabled => updateConfig.mutate({ enabled: config.enabled, host_enabled })}
              />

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

              <div className="probe-tabs" role="tablist" aria-label="探针视图切换">
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'network'}
                  className={'settings-section-button' + (tab === 'network' ? ' is-active' : '')}
                  onClick={() => setTab('network')}
                >
                  <Activity size={15} aria-hidden="true" /> 网络质量（TCPing）
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'host'}
                  className={'settings-section-button' + (tab === 'host' ? ' is-active' : '')}
                  onClick={() => setTab('host')}
                >
                  <Cpu size={15} aria-hidden="true" /> 主机资源
                </button>
              </div>
            </div>

            {tab === 'network' && (
              <>
                <section className="page-section-card">
                  <h2>监测目标列表</h2>
                  <TargetTable
                    targets={config.targets}
                    selectedTargetId={selectedTarget?.target_id ?? null}
                    busy={mutationBusy}
                    onSelect={targetId => setSearchParams(p => { p.set('target', targetId) }, true)}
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
                        <h2>{selectedTarget.label}</h2>
                        <p className="settings-hint">
                          目标 ID: <code>{selectedTarget.target_id}</code> · 周期 {Math.round(selectedTarget.interval_ms / 1000)}s · 超时 {selectedTarget.timeout_ms}ms
                        </p>
                      </div>
                    </div>

                    <TcpSummary
                      stats={historyQuery.data?.summary ?? selectedTarget.stats_5m}
                      fullRawWindow={historyQuery.data?.full_raw_window ?? windowKey === '5m'}
                      stale={config.status === 'stale'}
                    />

                    {historyQuery.isPending && <p className="probe-empty-note" role="status"><LoaderCircle size={15} className="spin" /> 正在加载趋势曲线…</p>}
                    {historyQuery.isError && <p className="inline-error" role="alert">{errorText(historyQuery.error)}</p>}
                    {historyQuery.data && (
                      <HistoryChart
                        history={historyQuery.data}
                        windowKey={windowKey}
                        onChangeWindow={w => setSearchParams(p => { p.set('window', w) }, true)}
                      />
                    )}
                  </section>
                )}
              </>
            )}

            {tab === 'host' && (
              <div className="page-section-card">
                <HostMetrics
                  hostEnabled={config.host_enabled}
                  hostSupported={config.host_supported}
                  latest={[liveHost, config.latest_host]
                    .filter(sample => sample?.revision === config.revision)
                    .sort((a, b) => (b?.received_at ?? 0) - (a?.received_at ?? 0))[0] ?? null}
                  history={hostHistoryQuery.data ?? null}
                />
              </div>
            )}
          </>
        )}
      </div>
    </div>
  )
}
