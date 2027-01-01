import { useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, Moon, Palette, RotateCcw, ShieldAlert, Sliders, Sun, Monitor, Trash2, Upload } from 'lucide-react'
import { errorText } from '../../api'
import { themeRuntimeKey, themesApi, themesListKey } from '../../sdk/themes'
import type { ThemeConfigField, ThemeSummary } from '../../sdk/themes'
import { useMaofanTheme } from '../../theme'
import { notifications } from '../../ui/Toast'
import {
  MfAlert,
  MfBadge,
  MfButton,
  MfInput,
  MfModal,
  MfSegmented,
  MfSelect,
  MfSpinner,
  MfSwitch,
} from '../../ui/Primitives'

export function AppearanceSettings({ csrf }: { csrf: string }) {
  const client = useQueryClient()
  const { colorScheme, setColorScheme } = useMaofanTheme()
  const fileInputRef = useRef<HTMLInputElement>(null)
  const [editingTheme, setEditingTheme] = useState<ThemeSummary | null>(null)
  const [draftConfig, setDraftConfig] = useState<Record<string, unknown>>({})

  const listQuery = useQuery({
    queryKey: themesListKey,
    queryFn: ({ signal }) => themesApi.list(signal),
  })

  const activateMutation = useMutation({
    mutationFn: (short: string) => themesApi.setActive(short, csrf),
    onSuccess: (_data, short) => {
      void client.invalidateQueries({ queryKey: themesListKey })
      void client.invalidateQueries({ queryKey: themeRuntimeKey })
      notifications.show({
        message: short === 'default' ? '已切换至内置默认主题，正在刷新页面…' : `已启用主题「${short}」，正在加载新界面…`,
        color: 'teal',
      })
      window.setTimeout(() => {
        window.location.reload()
      }, 350)
    },
    onError: err => notifications.show({ message: errorText(err), color: 'red' }),
  })

  const installMutation = useMutation({
    mutationFn: (file: File) => themesApi.install(file, csrf),
    onSuccess: ({ theme }) => {
      void client.invalidateQueries({ queryKey: themesListKey })
      notifications.show({ message: `主题包「${theme.name}」安装成功`, color: 'teal' })
    },
    onError: err => notifications.show({ message: errorText(err), color: 'red' }),
  })

  const deleteMutation = useMutation({
    mutationFn: (short: string) => themesApi.deleteTheme(short, csrf),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: themesListKey })
      void client.invalidateQueries({ queryKey: themeRuntimeKey })
      notifications.show({ message: '主题包已移除', color: 'teal' })
    },
    onError: err => notifications.show({ message: errorText(err), color: 'red' }),
  })

  const saveConfigMutation = useMutation({
    mutationFn: ({ short, config }: { short: string; config: Record<string, unknown> }) =>
      themesApi.saveConfig(short, config, csrf),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: themesListKey })
      void client.invalidateQueries({ queryKey: themeRuntimeKey })
      notifications.show({ message: '主题个性化设置已保存', color: 'teal' })
      setEditingTheme(null)
    },
    onError: err => notifications.show({ message: errorText(err), color: 'red' }),
  })

  function openConfigModal(theme: ThemeSummary) {
    setEditingTheme(theme)
    setDraftConfig({ ...theme.config })
  }

  function handleFileSelected(files: FileList | null) {
    const file = files?.[0]
    if (!file) return
    installMutation.mutate(file)
    if (fileInputRef.current) fileInputRef.current.value = ''
  }

  const themes = listQuery.data?.themes ?? []

  return (
    <div className="flex flex-col gap-6">
      {/* Color Scheme Mode */}
      <div className="flex items-center justify-between gap-4 flex-wrap pb-5 border-b" style={{ borderColor: 'var(--mf-border)' }}>
        <div>
          <div className="text-[14.5px] font-semibold" style={{ color: 'var(--mf-ink)' }}>深浅色模式</div>
          <div className="text-[12.5px] mt-0.5" style={{ color: 'var(--mf-muted)' }}>
            默认跟随系统自动切换，也可手动固定为浅色或深色
          </div>
        </div>
        <MfSegmented
          value={colorScheme}
          onChange={setColorScheme}
          options={[
            { value: 'light', label: <><Sun size={13} /> 浅色</> },
            { value: 'dark', label: <><Moon size={13} /> 深色</> },
            { value: 'auto', label: <><Monitor size={13} /> 跟随系统</> },
          ]}
        />
      </div>

      {/* Theme Pack Management Header */}
      <div className="flex items-center justify-between gap-3 flex-wrap">
        <div>
          <div className="flex items-center gap-2">
            <Palette size={16} style={{ color: 'var(--mf-accent)' }} />
            <span className="text-[15px] font-semibold" style={{ color: 'var(--mf-ink)' }}>UI 主题包管理</span>
          </div>
          <div className="text-[12.5px] mt-0.5" style={{ color: 'var(--mf-muted)' }}>
            支持上传 `.zip` / `.tar.gz` 独立前端主题包并热切换，也可直接挂载到服务端 `themes/` 目录
          </div>
        </div>

        <div className="flex items-center gap-2">
          <input
            ref={fileInputRef}
            type="file"
            accept=".zip,.tar.gz,.tgz"
            className="hidden"
            onChange={e => handleFileSelected(e.currentTarget.files)}
          />
          <MfButton
            variant="primary"
            size="sm"
            leftIcon={<Upload size={14} />}
            loading={installMutation.isPending}
            onClick={() => fileInputRef.current?.click()}
          >
            导入主题包 (.zip / .tar.gz)
          </MfButton>
        </div>
      </div>

      <MfAlert tone="info" icon={<ShieldAlert size={15} />}>
        <div>
          <strong>防自锁安全提示：</strong>切换第三方主题包或旧版 Mantine 主题包后，如果遇到页面异常或该主题不含主题管理入口，可随时访问{' '}
          <a href="/_recovery" className="underline font-semibold" style={{ color: 'inherit' }}>/_recovery</a>{' '}
          或{' '}
          <a href="/_builtin/settings/appearance" className="underline font-semibold" style={{ color: 'inherit' }}>/_builtin/settings/appearance</a>{' '}
          一键回退至内置 Maofan 主题。
        </div>
      </MfAlert>

      {listQuery.isPending && (
        <div className="flex justify-center py-8"><MfSpinner size={20} /></div>
      )}

      {listQuery.isError && (
        <MfAlert tone="danger">{errorText(listQuery.error)}</MfAlert>
      )}

      {/* Theme Pack Grid */}
      {!listQuery.isPending && themes.length > 0 && (
        <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
          {themes.map(theme => (
            <div
              key={theme.short}
              className="rounded-[15px] border overflow-hidden flex flex-col transition-all"
              style={{
                background: 'var(--mf-card-subtle)',
                borderColor: theme.active ? 'var(--mf-accent)' : 'var(--mf-border)',
                boxShadow: theme.active ? '0 0 0 1px var(--mf-accent)' : undefined,
              }}
            >
              {/* Preview banner */}
              <div
                className="relative h-[146px] w-full overflow-hidden border-b flex items-center justify-center"
                style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-bg)' }}
              >
                {theme.has_preview ? (
                  <img
                    src={themesApi.previewUrl(theme.short)}
                    alt={theme.name}
                    className="w-full h-full object-cover"
                  />
                ) : (
                  <div className="flex flex-col items-center gap-1.5" style={{ color: 'var(--mf-muted)' }}>
                    <Palette size={24} />
                    <span className="text-[12px]">{theme.name}</span>
                  </div>
                )}
                <div className="absolute top-2.5 right-2.5 flex items-center gap-1.5">
                  {theme.builtin && <MfBadge tone="info" size="sm">内置</MfBadge>}
                  {theme.active && <MfBadge tone="ok" size="sm"><Check size={11} /> 当前使用</MfBadge>}
                </div>
              </div>

              {/* Meta & actions */}
              <div className="p-4 flex flex-col gap-2.5 flex-1">
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="text-[14.5px] font-semibold truncate" style={{ color: 'var(--mf-ink)' }}>
                      {theme.name}
                    </div>
                    <div className="text-[11.5px] mt-0.5 tabular-nums" style={{ color: 'var(--mf-muted)' }}>
                      ID: {theme.short} {theme.version ? `· v${theme.version}` : ''} {theme.author ? `· ${theme.author}` : ''}
                    </div>
                  </div>
                </div>

                {theme.description && (
                  <p className="m-0 text-[12.5px] leading-relaxed flex-1" style={{ color: 'var(--mf-muted)' }}>
                    {theme.description}
                  </p>
                )}

                <div className="flex items-center justify-between gap-2 pt-2 border-t" style={{ borderColor: 'var(--mf-border)' }}>
                  <div className="flex items-center gap-1.5">
                    {!theme.active ? (
                      <MfButton
                        variant="primary"
                        size="sm"
                        loading={activateMutation.isPending && activateMutation.variables === theme.short}
                        onClick={() => activateMutation.mutate(theme.short)}
                      >
                        应用此主题
                      </MfButton>
                    ) : (
                      <MfBadge tone="ok" size="sm">已生效</MfBadge>
                    )}

                    {theme.config_schema.length > 0 && (
                      <MfButton
                        size="sm"
                        leftIcon={<Sliders size={13} />}
                        onClick={() => openConfigModal(theme)}
                      >
                        配置
                      </MfButton>
                    )}
                  </div>

                  {!theme.builtin && (
                    <MfButton
                      variant="danger"
                      size="sm"
                      leftIcon={<Trash2 size={13} />}
                      loading={deleteMutation.isPending && deleteMutation.variables === theme.short}
                      onClick={() => {
                        if (window.confirm(`确定卸载主题包「${theme.name}」吗？${theme.active ? '卸载后将自动回退到内置默认主题。' : ''}`)) {
                          deleteMutation.mutate(theme.short)
                        }
                      }}
                    >
                      卸载
                    </MfButton>
                  )}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}

      {/* Dynamic Theme Config Modal */}
      <MfModal
        opened={editingTheme !== null}
        onClose={() => !saveConfigMutation.isPending && setEditingTheme(null)}
        title={editingTheme ? `配置主题 · ${editingTheme.name}` : '主题配置'}
        size="md"
      >
        {editingTheme && (
          <form
            className="flex flex-col gap-4"
            onSubmit={e => {
              e.preventDefault()
              saveConfigMutation.mutate({ short: editingTheme.short, config: draftConfig })
            }}
          >
            {editingTheme.config_schema.map(field => (
              <ThemeConfigFieldInput
                key={field.key}
                field={field}
                value={draftConfig[field.key] ?? field.default}
                onChange={val => setDraftConfig(prev => ({ ...prev, [field.key]: val }))}
              />
            ))}

            <div className="flex items-center justify-between gap-2 pt-3 border-t" style={{ borderColor: 'var(--mf-border)' }}>
              <MfButton
                size="sm"
                variant="ghost"
                leftIcon={<RotateCcw size={13} />}
                onClick={() => {
                  const defaults: Record<string, unknown> = {}
                  for (const f of editingTheme.config_schema) defaults[f.key] = f.default
                  setDraftConfig(defaults)
                }}
              >
                恢复默认
              </MfButton>
              <div className="flex items-center gap-2">
                <MfButton size="sm" onClick={() => setEditingTheme(null)}>取消</MfButton>
                <MfButton type="submit" size="sm" variant="primary" loading={saveConfigMutation.isPending}>
                  保存配置
                </MfButton>
              </div>
            </div>
          </form>
        )}
      </MfModal>
    </div>
  )
}

function ThemeConfigFieldInput({
  field,
  value,
  onChange,
}: {
  field: ThemeConfigField
  value: unknown
  onChange: (val: unknown) => void
}) {
  if (field.type === 'boolean') {
    return (
      <div className="py-1">
        <MfSwitch
          label={field.label}
          description={field.description}
          checked={Boolean(value)}
          onChange={onChange}
        />
      </div>
    )
  }

  if (field.type === 'select' && field.options && field.options.length > 0) {
    return (
      <MfSelect
        label={field.label}
        description={field.description}
        value={String(value ?? '')}
        onChange={e => onChange(e.currentTarget.value)}
        options={field.options}
      />
    )
  }

  if (field.type === 'number') {
    return (
      <MfInput
        type="number"
        label={field.label}
        description={field.description}
        value={value === undefined || value === null ? '' : String(value)}
        onChange={e => onChange(Number(e.currentTarget.value))}
      />
    )
  }

  return (
    <MfInput
      type={field.type === 'color' ? 'color' : 'text'}
      label={field.label}
      description={field.description}
      value={String(value ?? '')}
      onChange={e => onChange(e.currentTarget.value)}
    />
  )
}
