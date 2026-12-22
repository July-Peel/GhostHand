/**
 * Pin-UI 组件体系的数据模型与属性接口定义（严格分离模型与组件实现）。
 */
import type { ReactNode } from 'react'
import type { Session } from '../../api'

/**
 * 工作台支持的双主题模式枚举值。
 */
export type ThemeMode = 'light' | 'dark'

/**
 * 双主题胶囊切换开关属性模型。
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
 * 分段胶囊选项卡的单个条目数据模型。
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
 * 分段胶囊选项卡组件属性模型（支持共享弹簧滑块动画）。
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
  /** 内部 `cmdk` 内容。 */
  children: ReactNode
}

/**
 * Pin-UI 双主题登录页属性模型。
 */
export interface PinLoginViewProps {
  /** 登录成功回写会话回调。 */
  onLogin: (session: Session) => void
  /** 当前主题模式。 */
  theme: ThemeMode
  /** 切换主题回调。 */
  onThemeChange: (next: ThemeMode) => void
  /** 顶部状态提示（如密码修改后需重新登录）。 */
  notice: string
}
