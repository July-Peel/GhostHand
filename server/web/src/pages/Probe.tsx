import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Alert,
  Badge,
  Box,
  Button,
  Card,
  Center,
  Checkbox,
  Code,
  Container,
  Divider,
  Group,
  Loader,
  Paper,
  SimpleGrid,
  Stack,
  Tabs,
  Text,
  Title,
} from '@mantine/core'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import { Activity, Check, Cpu, Plus, RefreshCw, Settings2, Wifi } from 'lucide-react'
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
import type { DeviceProbeDetail, ProbeTarget, ProbeTargetMutationInput, ProbeWindowKey } from '../services/probes'
import { useProbeStore } from '../state/probeStore'
import { ProbeSwitch } from '../components/probe/ProbeSwitch'
import { TargetEditor } from '../components/probe/TargetEditor'
import { TargetTable } from '../components/probe/TargetTable'
import { TcpSummary } from '../components/probe/TcpSummary'
import { LossChart } from '../components/probe/LossChart'
import { MultiLatencyChart } from '../components/probe/MultiLatencyChart'
import { HostMetrics } from '../components/probe/HostMetrics'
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

  const urlParams = useMemo(() => new URLSearchParams(search), [search])
  const urlTab = urlParams.get('tab')
  const tab: 'host' | 'latency' = urlTab === 'host' ? 'host' : 'latency'
  const urlTarget = urlParams.get('target')
  const rawWindow = urlParams.get('window') as ProbeWindowKey | null
  const windowKey: ProbeWindowKey = rawWindow && VALID_WINDOWS.has(rawWindow) ? rawWindow : '6h'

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
      client.setQueryData(probeConfigKey(device.id), updated)
      notifications.show({ message: '目标已删除', color: 'teal' })
      void client.invalidateQueries({ queryKey: probeSeriesKey(device.id, windowKey) })
      void client.invalidateQueries({ queryKey: probePresetsKey })
      void client.invalidateQueries({ queryKey: devicesKey })
    },
    onError: handleMutationError,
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

  function confirmDelete(target: ProbeTarget) {
    modals.openConfirmModal({
      title: `删除目标「${target.label}」`,
      children: <Text size="sm">设备将停止探测此目标，并立即删除其历史记录。</Text>,
      labels: { confirm: '确认删除', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => deleteTarget.mutate(target),
    })
  }

  if (!eligibility.eligible) {
    return (
      <Container size="lg" py="lg">
        <Card padding="lg"><Text size="sm" c="dimmed">{eligibility.reason}</Text></Card>
      </Container>
    )
  }

  if (configQuery.error instanceof ProbeServerUnsupportedError) {
    return (
      <Container size="lg" py="lg">
        <Card padding="lg"><Text size="sm" c="dimmed">当前服务端未提供探针接口</Text></Card>
      </Container>
    )
  }

  return (
    <Container size="xl" py={{ base: 'md', sm: 'lg' }} px={{ base: 'sm', sm: 'md' }}>
      <Stack gap="md">
        <Group justify="space-between" wrap="wrap" gap="xs">
          <Group gap="xs">
            <Title order={4}>{device.name} · 探针</Title>
            {streamStatus === 'reconnecting' && (
              <Badge size="xs" color="yellow" leftSection={<Wifi size={11} />}>重连中</Badge>
            )}
          </Group>
          <Group gap="xs">
            <Button size="xs" variant="default" leftSection={<Settings2 size={13} />} onClick={() => navigate(settingsPath('probe'))}>
              全局目标库
            </Button>
            <Button
              size="xs"
              variant="default"
              leftSection={<RefreshCw size={13} />}
              loading={configQuery.isFetching || seriesQuery.isFetching}
              onClick={() => {
                void configQuery.refetch()
                void seriesQuery.refetch()
              }}
            >
              刷新
            </Button>
            <Button
              size="xs"
              leftSection={<Plus size={14} />}
              disabled={!config || mutationBusy}
              onClick={() => setEditorMode(editorMode === 'create' ? 'closed' : 'create')}
            >
              自定义目标
            </Button>
          </Group>
        </Group>

        {conflictBanner && <Alert color="yellow" variant="light" withCloseButton onClose={() => setConflictBanner('')}>{conflictBanner}</Alert>}
        {configQuery.isPending && <Center py="xl"><Loader size="sm" /></Center>}
        {configQuery.isError && !(configQuery.error instanceof ProbeServerUnsupportedError) && (
          <Alert color="red" variant="light">{errorText(configQuery.error)}</Alert>
        )}

        {config && (
          <>
            <Card padding="md">
              <Stack gap="md">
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

                <Divider />

                <Stack gap="xs">
                  <Group justify="space-between" wrap="wrap" gap="xs">
                    <Text size="xs" fw={600} c="dimmed">全局 TCPing 目标（最多 8 个）</Text>
                    {bindingsDirty && (
                      <Group gap="xs">
                        <Button size="compact-xs" variant="default" disabled={mutationBusy} onClick={() => setSelectedPresetIds(null)}>
                          撤销
                        </Button>
                        <Button size="compact-xs" leftSection={<Check size={12} />} loading={syncBindings.isPending} disabled={mutationBusy} onClick={() => syncBindings.mutate(activePresetIds)}>
                          保存下发
                        </Button>
                      </Group>
                    )}
                  </Group>

                  {syncBindings.isError && <Alert color="red" variant="light" py={6}>{errorText(syncBindings.error)}</Alert>}

                  {presets.length === 0 ? (
                    <Group gap="xs">
                      <Text size="xs" c="dimmed">暂无全局目标</Text>
                      <Button size="compact-xs" variant="subtle" onClick={() => navigate(settingsPath('probe'))}>去添加</Button>
                    </Group>
                  ) : (
                    <SimpleGrid cols={{ base: 1, xs: 2, sm: 3, md: 4 }} spacing="xs">
                      {presets.map(preset => {
                        const checked = activePresetIds.includes(preset.preset_id)
                        return (
                          <Paper
                            key={preset.preset_id}
                            withBorder
                            p="xs"
                            radius="sm"
                            style={{
                              cursor: 'pointer',
                              borderColor: checked ? 'var(--mantine-color-indigo-5)' : undefined,
                              background: checked ? 'var(--mantine-color-indigo-light)' : undefined,
                            }}
                            onClick={() => !mutationBusy && togglePreset(preset.preset_id)}
                          >
                            <Group gap="xs" wrap="nowrap">
                              <Checkbox
                                size="xs"
                                checked={checked}
                                disabled={mutationBusy}
                                onChange={() => {}}
                                styles={{ input: { cursor: 'pointer' } }}
                              />
                              <Box w={8} h={8} style={{ borderRadius: '50%', background: preset.color, flexShrink: 0 }} />
                              <Box miw={0} flex={1}>
                                <Text size="xs" fw={600} truncate>{preset.label}</Text>
                                <Text size="11px" c="dimmed" truncate>{formatEndpoint(preset.host, preset.port)}</Text>
                              </Box>
                            </Group>
                          </Paper>
                        )
                      })}
                    </SimpleGrid>
                  )}
                </Stack>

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
              </Stack>
            </Card>

            <Tabs value={tab} onChange={v => v && setSearchParams(p => { p.set('tab', v) }, true)}>
              <Tabs.List mb="md">
                <Tabs.Tab value="latency" leftSection={<Activity size={14} />}>网络延迟</Tabs.Tab>
                <Tabs.Tab value="host" leftSection={<Cpu size={14} />}>主机资源</Tabs.Tab>
              </Tabs.List>

              <Tabs.Panel value="latency">
                <Stack gap="md">
                  <Card padding="md">
                    {seriesQuery.isPending && <Center py="xl"><Loader size="sm" /></Center>}
                    {seriesQuery.isError && <Alert color="red" variant="light">{errorText(seriesQuery.error)}</Alert>}
                    {seriesQuery.data && (
                      <MultiLatencyChart
                        data={seriesQuery.data}
                        windowKey={windowKey}
                        initialFocusTargetId={urlTarget}
                        onChangeWindow={w => setSearchParams(p => { p.set('window', w) }, true)}
                      />
                    )}
                  </Card>

                  <Card padding="md">
                    <Stack gap="sm">
                      <Group justify="space-between" wrap="wrap" gap="xs">
                        <Title order={5}>监测目标</Title>
                        {activeTargets.length > 1 && (
                          <Text size="xs" c="dimmed">拖拽可调整顺序，设备主页展示前 3 个启用的探针</Text>
                        )}
                      </Group>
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
                        onDelete={confirmDelete}
                        onReorder={targetIds => reorderTargets.mutate(targetIds)}
                      />
                    </Stack>
                  </Card>

                  {selectedTarget && (
                    <Card padding="md" key={`${device.id}::${selectedTarget.target_id}`}>
                      <Stack gap="md">
                        <Group justify="space-between" wrap="wrap" gap="xs">
                          <Group gap="xs">
                            <Title order={5}>{selectedTarget.label}</Title>
                            <Code fz="xs">{formatEndpoint(selectedTarget.host, selectedTarget.port)}</Code>
                          </Group>
                          <Text size="xs" c="dimmed">
                            周期 {Math.round(selectedTarget.interval_ms / 1000)}s · 超时 {selectedTarget.timeout_ms}ms
                          </Text>
                        </Group>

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
                      </Stack>
                    </Card>
                  )}
                </Stack>
              </Tabs.Panel>

              <Tabs.Panel value="host">
                <HostMetrics
                  hostEnabled={config.host_enabled}
                  hostSupported={config.host_supported}
                  latest={[liveHost, config.latest_host]
                    .filter(sample => sample?.revision === config.revision)
                    .sort((a, b) => (b?.received_at ?? 0) - (a?.received_at ?? 0))[0] ?? null}
                  history={hostHistoryQuery.data ?? null}
                />
              </Tabs.Panel>
            </Tabs>
          </>
        )}
      </Stack>
    </Container>
  )
}
