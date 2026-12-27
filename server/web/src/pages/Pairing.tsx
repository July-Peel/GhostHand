import { useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Alert,
  Anchor,
  Badge,
  Button,
  Card,
  Code,
  Container,
  CopyButton,
  FileButton,
  Group,
  Image,
  NumberInput,
  Paper,
  PasswordInput,
  Progress,
  Select,
  SimpleGrid,
  Stack,
  Tabs,
  Text,
  Textarea,
  TextInput,
  Title,
} from '@mantine/core'
import { Dropzone } from '@mantine/dropzone'
import { modals } from '@mantine/modals'
import { notifications } from '@mantine/notifications'
import { AlertCircle, Check, Copy, Download, RefreshCw, Upload } from 'lucide-react'
import { agentAPI, androidInstallerNames, linuxInstallerNames, windowsInstallerNames } from '../agent-api'
import type { AndroidInstallerFile, InstallerFile, LinuxInstallerFile, SSHAuthKind, WindowsInstallerFile } from '../agent-api'
import { devicesKey, errorText, FREE_CHAT_ID } from '../api'
import type { Device, Session } from '../api'
import { connections } from '../device-ui'
import { deviceDetailPath, useRouter } from '../app/router'

const pairingPlatforms = ['Windows', 'Linux', 'Android', 'SSH'] as const
const platformLabels: Record<Device['platform'], string> = { windows: 'Windows', linux: 'Linux', android: 'Android', chat: '闲聊' }
const windowsInstallerFilesKey = ['pairing', 'windows-files'] as const
const linuxInstallerFilesKey = ['pairing', 'linux-files'] as const
const androidInstallerFilesKey = ['pairing', 'android-files'] as const

function installerUploadKey(kind: 'windows' | 'linux' | 'android', name: string) {
  return `${kind}:${name}`
}

export function PairingPage({ session, devices }: { session: Session; devices: Device[] }) {
  const { navigate } = useRouter()
  const client = useQueryClient()
  const [platform, setPlatform] = useState<typeof pairingPlatforms[number]>('Windows')
  const [uploadError, setUploadError] = useState('')
  const [uploadProgress, setUploadProgress] = useState<Record<string, number>>({})
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({})
  const inFlightRef = useRef<Set<string>>(new Set())

  const pairing = useQuery({ queryKey: ['pairing'], queryFn: ({ signal }) => agentAPI.getPairing(signal), gcTime: 0 })
  const winFiles = useQuery({ queryKey: windowsInstallerFilesKey, queryFn: ({ signal }) => agentAPI.windowsInstallerFiles(signal) })
  const linuxFiles = useQuery({ queryKey: linuxInstallerFilesKey, queryFn: ({ signal }) => agentAPI.linuxInstallerFiles(signal) })
  const androidFiles = useQuery({
    queryKey: androidInstallerFilesKey,
    queryFn: ({ signal }) => agentAPI.androidInstallerFiles(signal),
    enabled: platform === 'Android',
  })

  const rotate = useMutation({
    mutationFn: () => agentAPI.rotatePairingKey(session.csrf_token),
    onSuccess: async data => {
      await client.cancelQueries({ queryKey: ['pairing'], exact: true })
      client.setQueryData(['pairing'], data)
      notifications.show({ message: '接入密钥已重置', color: 'teal' })
    },
  })

  const [sshName, setSSHName] = useState('')
  const [sshGroup, setSSHGroup] = useState('')
  const [sshHost, setSSHHost] = useState('')
  const [sshPort, setSSHPort] = useState<number | string>(22)
  const [sshUsername, setSSHUsername] = useState('root')
  const [sshAuthKind, setSSHAuthKind] = useState<SSHAuthKind>('password')
  const [sshSecret, setSSHSecret] = useState('')
  const [sshHostAgentID, setSSHHostAgentID] = useState('')

  const hostAgents = devices.filter(d => (d.platform === 'linux' || d.platform === 'windows') && !d.is_demo && !d.revoked && !d.ssh_managed && d.id !== FREE_CHAT_ID)

  const createSSH = useMutation({
    mutationFn: () => {
      const portNum = Number(sshPort)
      return agentAPI.createSSH({
        name: sshName.trim(),
        group: sshGroup.trim(),
        host: sshHost.trim(),
        port: Number.isFinite(portNum) && portNum > 0 ? portNum : 22,
        username: sshUsername.trim(),
        auth_kind: sshAuthKind,
        secret: sshSecret,
        host_agent_id: sshHostAgentID,
      }, session.csrf_token)
    },
    onSuccess: async result => {
      await client.invalidateQueries({ queryKey: devicesKey })
      notifications.show({ message: '已添加 SSH 设备', color: 'teal' })
      navigate(deviceDetailPath(result.device_id))
    },
  })

  async function handleUpload(kind: 'windows' | 'linux' | 'android', name: string, file: File) {
    const key = installerUploadKey(kind, name)
    if (inFlightRef.current.has(key)) return
    inFlightRef.current.add(key)
    setRowErrors(prev => {
      if (!(key in prev)) return prev
      const next = { ...prev }
      delete next[key]
      return next
    })
    setUploadProgress(prev => ({ ...prev, [key]: 0 }))

    const onProgress = (percent: number) => {
      setUploadProgress(prev => (prev[key] === percent ? prev : { ...prev, [key]: percent }))
    }

    try {
      if (kind === 'windows') {
        const savedFile = await agentAPI.uploadWindowsInstallerFile(name as typeof windowsInstallerNames[number], file, session.csrf_token, onProgress)
        await client.cancelQueries({ queryKey: windowsInstallerFilesKey, exact: true })
        client.setQueryData<WindowsInstallerFile[]>(windowsInstallerFilesKey, files =>
          files ? [...files.filter(item => item.name !== name), savedFile] : [savedFile])
        void client.invalidateQueries({ queryKey: windowsInstallerFilesKey, exact: true })
      } else if (kind === 'linux') {
        const savedFile = await agentAPI.uploadLinuxInstallerFile(name as typeof linuxInstallerNames[number], file, session.csrf_token, onProgress)
        await client.cancelQueries({ queryKey: linuxInstallerFilesKey, exact: true })
        client.setQueryData<LinuxInstallerFile[]>(linuxInstallerFilesKey, files =>
          files ? [...files.filter(item => item.name !== name), savedFile] : [savedFile])
        void client.invalidateQueries({ queryKey: linuxInstallerFilesKey, exact: true })
      } else {
        const savedFile = await agentAPI.uploadAndroidInstallerFile(name as typeof androidInstallerNames[number], file, session.csrf_token, onProgress)
        await client.cancelQueries({ queryKey: androidInstallerFilesKey, exact: true })
        client.setQueryData<AndroidInstallerFile[]>(androidInstallerFilesKey, files =>
          files ? [...files.filter(item => item.name !== name), savedFile] : [savedFile])
        void client.invalidateQueries({ queryKey: androidInstallerFilesKey, exact: true })
      }
      notifications.show({ message: `${name} 上传完成`, color: 'teal' })
    } catch (err) {
      setRowErrors(prev => ({ ...prev, [key]: errorText(err) }))
    } finally {
      inFlightRef.current.delete(key)
      setUploadProgress(prev => {
        if (!(key in prev)) return prev
        const next = { ...prev }
        delete next[key]
        return next
      })
    }
  }

  async function handleZoneDrop(kind: 'windows' | 'linux' | 'android', files: File[]) {
    if (files.length === 0) return
    setUploadError('')
    const expected = kind === 'windows'
      ? windowsInstallerNames
      : kind === 'linux'
        ? linuxInstallerNames
        : androidInstallerNames
    const unmatched: string[] = []
    const matchedByName = new Map<string, File>()
    for (const file of files) {
      const targetName = kind === 'linux'
        ? linuxInstallerNames[0]
        : expected.find(name => name.toLowerCase() === file.name.toLowerCase())
      if (!targetName) {
        unmatched.push(file.name)
        continue
      }
      matchedByName.set(targetName, file)
    }
    if (unmatched.length > 0) {
      setUploadError(`未识别文件：${unmatched.join('、')}（需匹配 ${expected.join(' / ')}）`)
    }
    if (matchedByName.size === 0) return
    await Promise.all(
      Array.from(matchedByName.entries(), ([targetName, file]) => handleUpload(kind, targetName, file)),
    )
  }

  function renderInstallerRow<Name extends string>({
    kind,
    name,
    saved,
    statusLoaded,
    accept,
    downloadURL,
  }: {
    kind: 'windows' | 'linux' | 'android'
    name: Name
    saved: InstallerFile<Name> | undefined
    statusLoaded: boolean
    accept?: string
    downloadURL?: string
  }) {
    const key = installerUploadKey(kind, name)
    const pct = uploadProgress[key]
    const uploading = pct !== undefined
    const rowError = rowErrors[key]

    return (
      <Paper key={name} withBorder p="xs" radius="sm">
        <Stack gap={6}>
          <Group justify="space-between" wrap="wrap" gap="xs">
            <Group gap="xs">
              <Text size="sm" fw={500} ff="monospace">{name}</Text>
              <Badge size="xs" color={saved ? 'teal' : 'gray'}>
                {saved ? `${(saved.size / (1024 * 1024)).toFixed(1)} MiB` : statusLoaded ? '未上传' : '—'}
              </Badge>
            </Group>
            <Group gap="xs">
              {saved && downloadURL && (
                <Anchor href={downloadURL} download size="xs">
                  <Group gap={3}><Download size={13} />下载</Group>
                </Anchor>
              )}
              {uploading ? (
                <Badge size="sm" color="indigo">{pct === 100 ? '保存中…' : `${pct}%`}</Badge>
              ) : (
                <FileButton
                  accept={accept}
                  onChange={file => { if (file) void handleUpload(kind, name, file) }}
                >
                  {props => (
                    <Button {...props} variant="default" size="compact-xs">
                      {saved ? '替换' : '上传'}
                    </Button>
                  )}
                </FileButton>
              )}
            </Group>
          </Group>
          {uploading && <Progress value={pct} size="xs" animated />}
          {rowError && <Text size="xs" c="red">{rowError}</Text>}
        </Stack>
      </Paper>
    )
  }

  const details = pairing.data
  const winReady = winFiles.isSuccess && windowsInstallerNames.every(n => winFiles.data.some(f => f.name === n))
  const linuxReady = linuxFiles.isSuccess && linuxInstallerNames.every(n => linuxFiles.data.some(f => f.name === n))

  function confirmRotateKey() {
    modals.openConfirmModal({
      title: '重置接入密钥',
      children: <Text size="sm">旧密钥将无法用于新设备接入。</Text>,
      labels: { confirm: '确认重置', cancel: '取消' },
      confirmProps: { color: 'red' },
      onConfirm: () => rotate.mutate(),
    })
  }

  return (
    <Container size="md" py={{ base: 'md', sm: 'lg' }} px={{ base: 'sm', sm: 'md' }}>
      <Stack gap="md">
        <Title order={3}>添加设备</Title>

        <Tabs value={platform} onChange={v => v && setPlatform(v as typeof pairingPlatforms[number])}>
          <Tabs.List mb="md">
            {pairingPlatforms.map(name => (
              <Tabs.Tab key={name} value={name}>{name}</Tabs.Tab>
            ))}
          </Tabs.List>

          {uploadError && (
            <Alert mb="md" color="red" icon={<AlertCircle size={15} />} withCloseButton onClose={() => setUploadError('')}>
              {uploadError}
            </Alert>
          )}

          <Tabs.Panel value="Windows">
            <Stack gap="md">
              <Card padding="md">
                <Stack gap="sm">
                  <Dropzone onDrop={files => void handleZoneDrop('windows', files)} multiple>
                    <Group justify="center" gap="xs" py="sm" style={{ pointerEvents: 'none' }}>
                      <Upload size={18} color="var(--mantine-color-dimmed)" />
                      <Text size="sm" c="dimmed">拖拽或点击上传 Windows 安装文件 (.exe)</Text>
                    </Group>
                  </Dropzone>
                  <Stack gap="xs">
                    {windowsInstallerNames.map(name => renderInstallerRow({
                      kind: 'windows',
                      name,
                      saved: winFiles.data?.find(f => f.name === name),
                      statusLoaded: winFiles.isSuccess,
                      accept: '.exe',
                    }))}
                  </Stack>
                  {winReady && details?.windows_install_command ? (
                    <Stack gap={6} mt="xs">
                      <Group justify="space-between">
                        <Text size="sm" fw={500}>PowerShell 安装命令</Text>
                        <CopyButton value={details.windows_install_command}>
                          {({ copied, copy }) => (
                            <Button size="compact-xs" variant="light" leftSection={copied ? <Check size={13} /> : <Copy size={13} />} onClick={copy}>
                              {copied ? '已复制' : '复制'}
                            </Button>
                          )}
                        </CopyButton>
                      </Group>
                      <Code block>{details.windows_install_command}</Code>
                    </Stack>
                  ) : (
                    <Text size="xs" c="dimmed">上传全部 3 个文件且服务端为 HTTPS 时自动生成安装命令</Text>
                  )}
                </Stack>
              </Card>
            </Stack>
          </Tabs.Panel>

          <Tabs.Panel value="Linux">
            <Card padding="md">
              <Stack gap="sm">
                <Dropzone onDrop={files => void handleZoneDrop('linux', files)} multiple={false}>
                  <Group justify="center" gap="xs" py="sm" style={{ pointerEvents: 'none' }}>
                    <Upload size={18} color="var(--mantine-color-dimmed)" />
                    <Text size="sm" c="dimmed">拖拽或点击上传 Linux ghosthand-core</Text>
                  </Group>
                </Dropzone>
                <Stack gap="xs">
                  {linuxInstallerNames.map(name => renderInstallerRow({
                    kind: 'linux',
                    name,
                    saved: linuxFiles.data?.find(f => f.name === name),
                    statusLoaded: linuxFiles.isSuccess,
                  }))}
                </Stack>
                {linuxReady && details?.linux_install_command && (
                  <Stack gap={6} mt="xs">
                    <Group justify="space-between">
                      <Text size="sm" fw={500}>Linux 安装命令</Text>
                      <CopyButton value={details.linux_install_command}>
                        {({ copied, copy }) => (
                          <Button size="compact-xs" variant="light" leftSection={copied ? <Check size={13} /> : <Copy size={13} />} onClick={copy}>
                            {copied ? '已复制' : '复制'}
                          </Button>
                        )}
                      </CopyButton>
                    </Group>
                    <Code block>{details.linux_install_command}</Code>
                  </Stack>
                )}
              </Stack>
            </Card>
          </Tabs.Panel>

          <Tabs.Panel value="Android">
            <Card padding="md">
              <Stack gap="md">
                <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="md">
                  <Dropzone onDrop={files => void handleZoneDrop('android', files)} multiple>
                    <Group justify="center" gap="xs" py="md" style={{ pointerEvents: 'none' }}>
                      <Upload size={18} color="var(--mantine-color-dimmed)" />
                      <Text size="sm" c="dimmed">上传 APK / 模块 ZIP / Core</Text>
                    </Group>
                  </Dropzone>

                  <Paper withBorder p="sm" radius="sm">
                    {pairing.isPending || rotate.isPending ? (
                      <Text size="sm" c="dimmed">获取二维码…</Text>
                    ) : details?.qr_png ? (
                      <Group wrap="nowrap" align="center" gap="md">
                        <Image
                          src={'data:image/png;base64,' + details.qr_png}
                          alt="Android 接入二维码"
                          w={128}
                          h={128}
                          radius="sm"
                        />
                        <Stack gap={4} miw={0}>
                          <Text size="sm" fw={600}>扫码接入</Text>
                          <Code fz="xs" style={{ wordBreak: 'break-all' }}>{details.server}</Code>
                        </Stack>
                      </Group>
                    ) : (
                      <Text size="xs" c="dimmed">
                        {details?.server.startsWith('https://') ? '二维码暂不可用' : '需配置 HTTPS 地址以启用扫码'}
                      </Text>
                    )}
                  </Paper>
                </SimpleGrid>

                <Stack gap="xs">
                  {androidInstallerNames.map(name => renderInstallerRow({
                    kind: 'android',
                    name,
                    saved: androidFiles.data?.find(f => f.name === name),
                    statusLoaded: androidFiles.isSuccess,
                    downloadURL: agentAPI.androidInstallerURL(name),
                  }))}
                </Stack>
              </Stack>
            </Card>
          </Tabs.Panel>

          <Tabs.Panel value="SSH">
            <Card padding="md">
              <form onSubmit={e => { e.preventDefault(); if (!createSSH.isPending) createSSH.mutate() }}>
                <Stack gap="sm">
                  <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="sm">
                    <TextInput label="设备名称" placeholder="内网编译机" maxLength={80} required value={sshName} onChange={e => setSSHName(e.currentTarget.value)} />
                    <TextInput label="分组" placeholder="选填" maxLength={80} value={sshGroup} onChange={e => setSSHGroup(e.currentTarget.value)} />
                  </SimpleGrid>
                  <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="sm">
                    <TextInput label="主机地址" placeholder="192.168.1.50" maxLength={255} required value={sshHost} onChange={e => setSSHHost(e.currentTarget.value)} />
                    <NumberInput label="端口" min={1} max={65535} value={sshPort} onChange={setSSHPort} required />
                  </SimpleGrid>
                  <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="sm">
                    <TextInput label="用户名" required value={sshUsername} onChange={e => setSSHUsername(e.currentTarget.value)} />
                    <Select
                      label="认证方式"
                      value={sshAuthKind}
                      onChange={v => v && setSSHAuthKind(v as SSHAuthKind)}
                      data={[
                        { value: 'password', label: '密码' },
                        { value: 'private_key', label: 'SSH 私钥' },
                      ]}
                    />
                  </SimpleGrid>
                  {sshAuthKind === 'password' ? (
                    <PasswordInput label="密码" autoComplete="new-password" required value={sshSecret} onChange={e => setSSHSecret(e.currentTarget.value)} />
                  ) : (
                    <Textarea label="SSH 私钥" minRows={4} autosize required value={sshSecret} onChange={e => setSSHSecret(e.currentTarget.value)} />
                  )}
                  <Select
                    label="发起节点"
                    value={sshHostAgentID}
                    onChange={v => setSSHHostAgentID(v ?? '')}
                    data={[
                      { value: '', label: '服务端直连' },
                      ...hostAgents.map(agent => ({
                        value: agent.id,
                        label: `${agent.name}（${connections[agent.conn_state]} · ${platformLabels[agent.platform]}）`,
                      })),
                    ]}
                  />
                  {createSSH.isError && (
                    <Alert color="red" icon={<AlertCircle size={15} />} variant="light">{errorText(createSSH.error)}</Alert>
                  )}
                  <Group justify="flex-end">
                    <Button
                      type="submit"
                      loading={createSSH.isPending}
                      disabled={!sshName.trim() || !sshHost.trim() || !sshUsername.trim() || !sshSecret}
                    >
                      添加 SSH 设备
                    </Button>
                  </Group>
                </Stack>
              </form>
            </Card>
          </Tabs.Panel>
        </Tabs>

        {platform !== 'SSH' && details && (
          <Card padding="md">
            <Stack gap="sm">
              <Group justify="space-between" align="center" wrap="wrap">
                <Text size="sm" fw={600}>接入密钥</Text>
                {!details.managed_by_env && (
                  <Button
                    size="compact-xs"
                    variant="subtle"
                    color="red"
                    leftSection={<RefreshCw size={13} />}
                    loading={rotate.isPending}
                    onClick={confirmRotateKey}
                  >
                    重置
                  </Button>
                )}
              </Group>
              <Group gap="xs" wrap="nowrap">
                <TextInput value={details.key} readOnly flex={1} styles={{ input: { fontFamily: 'var(--mantine-font-family-monospace)' } }} />
                <CopyButton value={details.key}>
                  {({ copied, copy }) => (
                    <Button variant="default" leftSection={copied ? <Check size={14} /> : <Copy size={14} />} onClick={copy}>
                      {copied ? '已复制' : '复制'}
                    </Button>
                  )}
                </CopyButton>
              </Group>
              {rotate.isError && <Alert color="red" variant="light">{errorText(rotate.error)}</Alert>}
              <Group gap="md" wrap="wrap">
                <Group gap={6}><Text size="xs" c="dimmed">地址</Text><Code fz="xs">{details.server}</Code></Group>
                {details.fingerprint && (
                  <Group gap={6}><Text size="xs" c="dimmed">指纹</Text><Code fz="xs">{details.fingerprint}</Code></Group>
                )}
              </Group>
            </Stack>
          </Card>
        )}
      </Stack>
    </Container>
  )
}
