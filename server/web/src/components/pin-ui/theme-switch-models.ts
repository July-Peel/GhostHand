/**
 * Pin-UI 原生 ThemeSwitch 物理特效引擎的内部数据结构模型（严格分离模型定义与算法实现）。
 */

/**
 * 水洼不规则外轮廓的单个子圆瓣偏移模型。
 */
export interface Lobe {
  /** 水平归一化偏移。 */
  dx: number
  /** 垂直归一化偏移。 */
  dy: number
  /** 相对主半径缩放比例。 */
  s: number
}

/**
 * 细雨或烟花落点扩散斑块模型。
 */
export interface Spot {
  /** 中心 X 坐标。 */
  x: number
  /** 中心 Y 坐标。 */
  y: number
  /** 生成时间戳（毫秒）。 */
  born: number
  /** 初始半径。 */
  r0: number
  /** 最大扩展半径。 */
  rmax: number
  /** 边缘圆瓣列表。 */
  lobes: Lobe[]
  /** 可选自定义扩展时间常数。 */
  tau?: number
  /** 可选自定义蠕变扩散速率。 */
  creep?: number
}

/**
 * 随主题扩散被波及切换的目标 DOM 控件模型。
 */
export interface Target {
  /** 目标控件元素。 */
  el: HTMLElement
  /** 中心 X 坐标。 */
  x: number
  /** 中心 Y 坐标。 */
  y: number
  /** 是否已完成新主题翻转。 */
  done: boolean
}

/**
 * 烟花爆炸后的单颗星粒运动模型。
 */
export interface Star {
  /** 爆炸起始 X 坐标。 */
  x0: number
  /** 爆炸起始 Y 坐标。 */
  y0: number
  /** 初始水平速度。 */
  vx: number
  /** 初始垂直速度。 */
  vy: number
  /** 生成时间戳（毫秒）。 */
  born: number
  /** 落定后初始圆点半径。 */
  r0: number
  /** 最终绽放最大半径。 */
  rmax: number
}

/**
 * 单枚烟花火箭弹体发射与引爆模型。
 */
export interface Shell {
  /** 发射点 X 坐标。 */
  x0: number
  /** 发射点 Y 坐标。 */
  y0: number
  /** 爆炸目标点 X 坐标。 */
  tx: number
  /** 爆炸目标点 Y 坐标。 */
  ty: number
  /** 发射时间（毫秒）。 */
  launch: number
  /** 飞行时长（毫秒）。 */
  flight: number
  /** 引爆时间（毫秒）。 */
  burst: number
  /** 礼花形态（环形或牡丹）。 */
  kind: 'ring' | 'peony'
  /** 是否附带噼啪尾音。 */
  crackle: boolean
  /** 飞行速度系数。 */
  speed: number
  /** 轨迹弯曲偏置。 */
  curve: number
  /** 是否已发射。 */
  launched: boolean
  /** 是否已完成引爆。 */
  burstDone: boolean
  /** 炸出的星粒数组。 */
  stars: Star[]
  /** 尾迹火花累积计数。 */
  sparkDebt: number
  /** 上一帧位置坐标。 */
  prevPos: { x: number; y: number } | null
}

/**
 * 整场烟花（Diwali）预计算覆盖方案模型。
 */
export interface DiwaliPlan {
  /** 全部火箭弹体集合。 */
  shells: Shell[]
  /** 全部星粒集合。 */
  stars: Star[]
  /** 起始引爆中心斑块。 */
  ignition: Spot
  /** 保证全屏覆盖的最终半径缩放系数。 */
  scale: number
  /** 开始加速融合的时间点（毫秒）。 */
  mergeStart: number
  /** 融合推进速率系数。 */
  mergeK: number
}

/**
 * 细雨（Rain）特效中的单颗雨滴物理模型。
 */
export interface Drop {
  /** 景深层次（0 远景至 1 近景）。 */
  z: number
  /** 下落终端速度。 */
  speed: number
  /** 雨丝长度。 */
  len: number
  /** 雨丝线宽。 */
  width: number
  /** 不透明度。 */
  alpha: number
  /** 入场起点 X 坐标。 */
  x0: number
  /** 入场起点 Y 坐标。 */
  y0: number
  /** 落地 X 坐标。 */
  landX: number
  /** 落地 Y 坐标。 */
  landY: number
  /** 入场时间（毫秒）。 */
  spawn: number
  /** 落地时间（毫秒）。 */
  land: number
  /** 是否落地形成水洼。 */
  puddle: boolean
  /** 是否已落地。 */
  landed: boolean
  /** 是否为首颗主雨滴。 */
  hero?: boolean
  /** 关联的水洼斑块。 */
  spot?: Spot
}
