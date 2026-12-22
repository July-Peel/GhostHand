/**
 * Pin-UI 原生组件体系的数据模型与属性接口定义（严格分离模型定义与组件实现）。
 */
import type { DragEventHandler, FormEvent, InputHTMLAttributes, KeyboardEvent, ReactNode } from 'react'
import type { Session } from '../../api'

/**
 * 工作台支持的双主题模式枚举值。
 */
export type ThemeMode = 'light' | 'dark'

/**
 * Pin-UI ThemeSwitch 原生过渡特效名称。
 */
export type ThemeEffectName = 'droplet' | 'rain' | 'diwali'

/**
 * Pin-UI ThemeSwitch 原生引擎句柄接口。
 */
export interface ThemeSwitchEngine {
  /** 按当前特效触发一次主题切换。 */
  toggle: () => void
  /** 预热烟花方案与音频上下文。 */
  prepare: () => void
  /** 返回当前是否正处于切换动画中。 */
  busy: () => boolean
  /** 销毁事件监听与定时器资源。 */
  destroy: () => void
}

/**
 * Pin-UI ThemeSwitch 引擎初始化参数模型。
 */
export interface ThemeSwitchEngineOptions {
  /** 场景根节点元素。 */
  root: HTMLElement
  /** 触发切换的按钮元素。 */
  button: HTMLButtonElement
  /** 顶层粒子/水滴特效层元素。 */
  fx: HTMLElement
  /** 读取当前所选特效的回调。 */
  effect: () => ThemeEffectName
  /** 读取是否开启合成音效的回调。 */
  sound: () => boolean
  /** 当新主题完全覆盖场景时提交主题的回调。 */
  onCommit: (theme: ThemeMode) => void
}

/**
 * Pin-UI ThemeSwitch 原生组件属性模型。
 */
export interface ThemeSwitchProps {
  /** 当前主题（外部变更时即时同步）。 */
  theme?: ThemeMode
  /** 动画完成覆盖后提交新主题的回调。 */
  onThemeChange?: (theme: ThemeMode) => void
  /** 默认选中的切换特效。 */
  defaultEffect?: ThemeEffectName
  /** 特效切换回调。 */
  onEffectChange?: (effect: ThemeEffectName) => void
  /** 是否启用合成音效。 */
  sound?: boolean
  /** 是否铺满父容器。 */
  fill?: boolean
  /** 可选附加样式类。 */
  className?: string
}

/**
 * 顶栏紧凑型 Pin-UI 主题按钮属性模型。
 */
export interface PinThemeSwitchProps {
  /** 当前生效主题（浅色或深色）。 */
  theme: ThemeMode
  /** 切换至指定主题的回调函数。 */
  onChange: (next: ThemeMode) => void
  /** 可选附加样式类。 */
  className?: string
}

/**
 * Pin-UI HaloSignIn 原生登录页属性模型。
 */
export interface HaloSignInProps {
  /** 登录成功回写会话回调。 */
  onLogin: (session: Session) => void
  /** 当前主题模式。 */
  theme: ThemeMode
  /** 切换主题回调。 */
  onThemeChange: (next: ThemeMode) => void
  /** 顶部状态提示（如密码修改后需重新登录）。 */
  notice: string
}

/**
 * Pin-UI HaloSignIn 单行输入域属性模型。
 */
export type HaloFieldProps = {
  /** 输入框无障碍标签与占位提示。 */
  label: string
  /** 左侧图标节点。 */
  icon: ReactNode
  /** 右侧尾随交互节点（如密码显隐按钮）。 */
  trailing?: ReactNode
} & Omit<InputHTMLAttributes<HTMLInputElement>, 'placeholder'>

/**
 * Pin-UI HaloSignIn 提交按钮状态枚举值。
 */
export type HaloSubmitStatus = 'idle' | 'loading' | 'done'

/**
 * Pin-UI LiquidTabs 单个选项卡数据模型。
 */
export interface LiquidTabOption<T extends string = string> {
  /** 选项卡唯一值。 */
  value: T
  /** 展示标题。 */
  label: string
  /** 可选前置图标。 */
  icon?: ReactNode
}

/**
 * Pin-UI LiquidTabs 原生液态选项卡组件属性模型。
 */
export interface LiquidTabsProps<T extends string = string> {
  /** 选项卡列表。 */
  tabs: LiquidTabOption<T>[]
  /** 当前激活值。 */
  value: T
  /** 切换回调。 */
  onChange: (value: T) => void
  /** 面板主体内容。 */
  children: ReactNode
  /** 圆角半径（0–40px）。 */
  corner?: number
  /** 显式主题，省略时自动跟随全局 `data-theme`。 */
  theme?: ThemeMode
  /** 屏幕阅读器标签。 */
  ariaLabel?: string
  /** 是否占满父容器宽度。 */
  fullWidth?: boolean
  /** 附加样式类。 */
  className?: string
}

/**
 * Pin-UI SearchCard 单条检索结果数据模型。
 */
export interface SearchCardItem {
  /** 唯一标识。 */
  id: string
  /** 主标题。 */
  title: string
  /** 副标题。 */
  subtitle: string
  /** 分类或状态右侧元信息。 */
  meta?: string
  /** 用于关键词匹配的附加词条。 */
  keywords?: string[]
  /** 左侧图标节点。 */
  icon?: ReactNode
  /** 图标磁贴背景色。 */
  tileTone?: 'indigo' | 'blue' | 'emerald' | 'amber' | 'slate'
}

/**
 * Pin-UI SearchCard 底部筛选胶囊数据模型。
 */
export interface SearchCardCategory {
  /** 分类值。 */
  value: string
  /** 分类标题。 */
  label: string
  /** 可选数量角标。 */
  count?: number
}

/**
 * Pin-UI SearchCard 原生变形搜索卡片属性模型。
 */
export interface SearchCardProps {
  /** 受控搜索词。 */
  query: string
  /** 搜索词变更回调。 */
  onQueryChange: (next: string) => void
  /** 候选结果条目。 */
  items: SearchCardItem[]
  /** 选中某条结果时触发。 */
  onSelect: (item: SearchCardItem) => void
  /** 可选底部快捷分类芯片。 */
  categories?: SearchCardCategory[]
  /** 当前激活分类。 */
  activeCategory?: string
  /** 分类变更回调。 */
  onCategoryChange?: (value: string) => void
  /** 占位提示词。 */
  placeholder?: string
  /** 面板标题。 */
  heading?: string
  /** 空列表提示。 */
  emptyText?: string
  /** 是否注册全局 Ctrl+K / ⌘K 快捷键。 */
  shortcut?: boolean
  /** 卡片圆角。 */
  corner?: number
  /** 显式主题。 */
  theme?: ThemeMode
  /** 附加样式类。 */
  className?: string
}

/**
 * Pin-UI TaskCard 语义色板值。
 */
export type PinTaskTone = 'red' | 'orange' | 'blue' | 'gray' | 'amber' | 'violet' | 'green'

/**
 * Pin-UI TaskCard 单条步骤/子任务数据模型。
 */
export interface PinTaskStepItem {
  /** 唯一键。 */
  key: string | number
  /** 步骤描述文本。 */
  label: string
  /** 是否已完成。 */
  done: boolean
  /** 右侧耗时或时间文本。 */
  meta?: string
}

/**
 * Pin-UI TaskCard 原生任务进度卡片属性模型。
 */
export interface PinTaskCardProps {
  /** 任务标题。 */
  title: string
  /** 可选副标题或说明（如模拟任务）。 */
  subtitle?: string
  /** 当前状态标签文本。 */
  statusLabel: string
  /** 当前状态语义色。 */
  statusTone: PinTaskTone
  /** 已完成步骤数。 */
  stepDone: number
  /** 总步骤数。 */
  stepTotal: number
  /** 进度摘要行文字。 */
  progressNote?: string
  /** 已用时长文案（如 `1.4 s`）。 */
  elapsedText?: string | null
  /** 连接树步骤列表。 */
  steps: PinTaskStepItem[]
  /** 是否默认展开步骤树。 */
  defaultStepsOpen?: boolean
  /** 右侧/底部控制按钮区。 */
  actions?: ReactNode
  /** 附加告警或错误节点。 */
  alerts?: ReactNode
  /** 显式主题。 */
  theme?: ThemeMode
  /** 附加样式类。 */
  className?: string
}

/**
 * Pin-UI PromptComposer 原生聊天输入外壳属性模型。
 */
export interface PromptComposerProps {
  /** 表单提交事件。 */
  onSubmit: (event: FormEvent<HTMLFormElement>) => void
  /** 当前左侧模型/模式胶囊标签。 */
  badgeLabel: string
  /** 顶部的快捷指令芯片插槽。 */
  quickCommandsSlot?: ReactNode
  /** 错误提示插槽。 */
  errorSlot?: ReactNode
  /** 浮层菜单（@设备引用 / 斜杠指令）插槽。 */
  popoverSlot?: ReactNode
  /** 待发送附件预览插槽。 */
  attachmentsSlot?: ReactNode
  /** 主输入区域（受控 textarea）插槽。 */
  inputSlot: ReactNode
  /** 左侧附加工具按钮（如上传图片）插槽。 */
  leadingToolsSlot?: ReactNode
  /** 是否处于可发送状态。 */
  canSend: boolean
  /** 是否正在发送。 */
  sending?: boolean
  /** 是否处于图片拖拽悬停态。 */
  dragging?: boolean
  /** 拖拽进入/悬停事件。 */
  onDragOver?: DragEventHandler<HTMLDivElement>
  /** 拖拽离开事件。 */
  onDragLeave?: DragEventHandler<HTMLDivElement>
  /** 拖拽释放事件。 */
  onDrop?: DragEventHandler<HTMLDivElement>
  /** 底部键盘提示。 */
  hint?: string
  /** 显式主题。 */
  theme?: ThemeMode
}

/**
 * Pin-UI SelectionList 单条磁性选项数据模型。
 */
export interface SelectionListItem<T extends string = string> {
  /** 唯一值。 */
  value: T
  /** 展示文本。 */
  label: string
  /** 色块与选中填充主色。 */
  accent: string
  /** 圆点与选中色块深色。 */
  dark: string
  /** 选中后文字颜色。 */
  activeText: string
  /** 可选图标节点（渲染于色块内）。 */
  icon?: ReactNode
}

/**
 * Pin-UI SelectionList 原生磁性单选列表属性模型。
 */
export interface SelectionListProps<T extends string = string> {
  /** 选项列表。 */
  items: SelectionListItem<T>[]
  /** 受控选中值。 */
  value: T
  /** 选中变更回调。 */
  onChange: (value: T) => void
  /** 无障碍分组标签。 */
  label: string
  /** 显式主题。 */
  theme?: ThemeMode
  /** 紧凑模式（适配侧栏导航）。 */
  compact?: boolean
  /** 附加样式类。 */
  className?: string
}

/**
 * Pin-UI Chips 单个 3D 触感芯片数据模型。
 */
export interface PinChipItem<T extends string = string> {
  /** 唯一值。 */
  id: T
  /** 展示文本。 */
  label: string
  /** 可选图标。 */
  icon?: ReactNode
  /** 是否禁用。 */
  disabled?: boolean
}

/**
 * Pin-UI Chips 原生 3D 触感芯片组属性模型。
 */
export interface PinChipsProps<T extends string = string> {
  /** 芯片条目列表。 */
  items: PinChipItem<T>[]
  /** 当前选中值（传入 `null` 表示瞬时点击按钮模式）。 */
  value?: T | null
  /** 选中或点击回调。 */
  onSelect: (id: T) => void
  /** 无障碍标签。 */
  ariaLabel: string
  /** 圆角半径（px）。 */
  corner?: number
  /** 投影强度（0–100）。 */
  shadow?: number
  /** 紧凑尺寸（用于工具栏与快捷指令栏）。 */
  compact?: boolean
  /** 是否开启轻量触感点击音效。 */
  sound?: boolean
  /** 显式主题。 */
  theme?: ThemeMode
  /** 附加样式类。 */
  className?: string
}

/**
 * Pin-UI DynamicDropZone 原生黑洞文件拖拽上传区属性模型。
 */
export interface DynamicDropZoneProps {
  /** 接收文件列表的回调（拖拽或点击选择均触发）。 */
  onDrop: (files: File[]) => void
  /** 原生 `<input type="file">` 的 accept 过滤规则。 */
  accept?: string
  /** 是否允许一次选择多个文件。 */
  multiple?: boolean
  /** 是否禁用交互。 */
  disabled?: boolean
  /** 外部上传进行中状态。 */
  uploading?: boolean
  /** 外部上传进度百分比（0–100）。 */
  uploadPct?: number
  /** 静止态提示文案。 */
  idleLabel?: string
  /** 拖拽悬停态提示文案。 */
  overLabel?: string
  /** 上传中文案。 */
  uploadingLabel?: string
  /** 完成态文案。 */
  doneLabel?: string
  /** 圆角半径（0–40px）。 */
  corner?: number
  /** 显式主题。 */
  theme?: ThemeMode
  /** 附加样式类。 */
  className?: string
}

/**
 * Pin-UI SlingSlider 原生弹弓物理滑块属性模型。
 */
export interface SlingSliderProps {
  /** 当前受控数值（0–100）。 */
  value: number
  /** 数值变化回调（0–100）。 */
  onChange: (value: number) => void
  /** 无障碍标签。 */
  label?: string
  /** 是否禁用交互。 */
  disabled?: boolean
  /** 是否显示底部操作提示。 */
  hint?: boolean
  /** 紧凑模式（适配播放控制条）。 */
  compact?: boolean
  /** 显式主题。 */
  theme?: ThemeMode
  /** 附加样式类。 */
  className?: string
}

/**
 * 分段胶囊选项卡的单个条目数据模型（保留兼容导出）。
 */
export interface PinTabItem<T extends string = string> {
  /** 选项卡唯一键值。 */
  value: T
  /** 选项卡展示文本。 */
  label: string
  /** 可选前置图标节点。 */
  icon?: ReactNode
  /** 可选角标数字或文本。 */
  badge?: string | number
}

/**
 * 分段胶囊选项卡组件属性模型（保留兼容导出）。
 */
export interface PinPillTabsProps<T extends string = string> {
  /** 选项卡列表。 */
  items: PinTabItem<T>[]
  /** 当前选中键值。 */
  value: T
  /** 选中变化回调。 */
  onChange: (value: T) => void
  /** 同一布局中用于隔离 `layoutId` 弹簧轨道的唯一命名空间。 */
  layoutId: string
  /** 屏幕阅读器区域标签。 */
  ariaLabel: string
  /** 排列方向（水平胶囊条或垂直侧边导航）。 */
  orientation?: 'horizontal' | 'vertical'
  /** 可选附加样式类。 */
  className?: string
}

/**
 * 聚光灯交互卡片属性模型。
 */
export interface PinSpotlightCardProps {
  /** 卡片内部渲染内容。 */
  children: ReactNode
  /** 可选附加样式类。 */
  className?: string
  /** 卡片唯一数据属性标识（供焦点恢复与测试定位）。 */
  dataDeviceCard?: string
  /** 是否处于焦点高亮态。 */
  focused?: boolean
  /** 列表进场错峰索引。 */
  index?: number
}

/**
 * Pin-UI 页面路由切换容器属性模型。
 */
export interface PinPageTransitionProps {
  /** 路由变更标识键，键变化时触发轻盈弹簧过渡。 */
  routeKey: string
  /** 当前路由页面内容。 */
  children: ReactNode
  /** 可选附加样式类。 */
  className?: string
}

/**
 * Pin-UI 玻璃态命令面板属性模型。
 */
export interface PinCommandDialogProps {
  /** 是否打开命令面板。 */
  open: boolean
  /** 关闭命令面板回调。 */
  onClose: () => void
  /** 面板标题。 */
  title?: string
  /** 内部内容。 */
  children: ReactNode
}

/**
 * 兼容旧版登录页属性模型别名。
 */
export type PinLoginViewProps = HaloSignInProps

/**
 * 通用键盘事件类型再导出。
 */
export type PinKeyboardEvent = KeyboardEvent<HTMLElement>
