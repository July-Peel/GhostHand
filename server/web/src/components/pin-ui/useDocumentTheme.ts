/**
 * 监听文档根节点的 `data-theme` 属性变化，为所有 Pin-UI 原生组件提供实时同步的双主题状态。
 */
import { useEffect, useState } from 'react'
import type { ThemeMode } from './models'

/**
 * 读取当前文档根节点生效的主题模式。
 */
function readDocumentTheme(): ThemeMode {
  if (typeof document === 'undefined') return 'light'
  return document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light'
}

/**
 * 返回与全局 `document.documentElement.dataset.theme` 保持同步的主题值（显式传入时优先使用外部值）。
 */
export function useDocumentTheme(explicit?: ThemeMode): ThemeMode {
  const [current, setCurrent] = useState<ThemeMode>(readDocumentTheme)

  useEffect(() => {
    if (explicit) return
    setCurrent(readDocumentTheme())
    const observer = new MutationObserver(() => {
      setCurrent(readDocumentTheme())
    })
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    })
    return () => observer.disconnect()
  }, [explicit])

  return explicit ?? current
}
