/**
 * 移植自 shadcn-labs/Pin-UI 原生组件 `SearchCard`：具备平滑展开面板、跟随指针滑动的高亮背板（`.psearch__sheet`）与分类筛选芯片。
 */
import { useEffect, useMemo, useRef, useState } from 'react'
import { AnimatePresence, motion, useReducedMotion } from 'motion/react'
import { Search, X } from 'lucide-react'
import { cn } from '../../lib/utils'
import { useDocumentTheme } from './useDocumentTheme'
import type { SearchCardProps } from './models'
import './search-card.css'

const ROW_H = 54
const glideEase = [0.23, 1, 0.32, 1] as const

/**
 * 渲染 Pin-UI 原生 SearchCard 变形搜索卡片组件。
 */
export function SearchCard({
  query,
  onQueryChange,
  items,
  onSelect,
  categories,
  activeCategory,
  onCategoryChange,
  placeholder = '搜索设备、系统或分组…',
  heading = '快速匹配结果',
  emptyText = '没有找到匹配项',
  shortcut = false,
  corner = 18,
  theme,
  className,
}: SearchCardProps) {
  const resolvedTheme = useDocumentTheme(theme)
  const reduced = useReducedMotion()
  const [open, setOpen] = useState(false)
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null)
  const rootRef = useRef<HTMLDivElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase()
    if (!needle) return items.slice(0, 6)
    return items
      .filter(item => {
        const hay = [item.title, item.subtitle, item.meta ?? '', ...(item.keywords ?? [])]
          .join(' ')
          .toLowerCase()
        return hay.includes(needle)
      })
      .slice(0, 8)
  }, [items, query])

  useEffect(() => {
    if (!open) return
    function onPointerDown(event: PointerEvent) {
      if (!rootRef.current?.contains(event.target as Node)) {
        setOpen(false)
        setHoveredIdx(null)
      }
    }
    window.addEventListener('pointerdown', onPointerDown)
    return () => window.removeEventListener('pointerdown', onPointerDown)
  }, [open])

  useEffect(() => {
    if (!shortcut) return
    function onKeyDown(event: KeyboardEvent) {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        setOpen(true)
        inputRef.current?.focus()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [shortcut])

  const radius = Math.min(32, Math.max(10, corner))

  return (
    <div
      ref={rootRef}
      className={cn('psearch', open && 'psearch--open', className)}
      data-theme={resolvedTheme}
    >
      <div
        className={cn('psearch__card', open && 'psearch__card--open')}
        style={{ borderRadius: radius }}
        onClick={() => inputRef.current?.focus()}
      >
        <div className="psearch__bar">
          <span className="psearch__glass" aria-hidden="true">
            <Search size={16} />
          </span>
          <input
            ref={inputRef}
            type="search"
            className="psearch__input"
            aria-label={placeholder}
            placeholder={placeholder}
            value={query}
            onFocus={() => setOpen(true)}
            onChange={event => {
              onQueryChange(event.target.value)
              setOpen(true)
              setHoveredIdx(0)
            }}
            onKeyDown={event => {
              if (event.key === 'Escape') {
                if (query) {
                  onQueryChange('')
                } else {
                  setOpen(false)
                  inputRef.current?.blur()
                }
              } else if (event.key === 'ArrowDown' && filtered.length > 0) {
                event.preventDefault()
                setOpen(true)
                setHoveredIdx(prev => (prev === null ? 0 : (prev + 1) % filtered.length))
              } else if (event.key === 'ArrowUp' && filtered.length > 0) {
                event.preventDefault()
                setOpen(true)
                setHoveredIdx(prev => (prev === null ? filtered.length - 1 : (prev - 1 + filtered.length) % filtered.length))
              } else if (event.key === 'Enter' && open && filtered.length > 0) {
                const chosen = filtered[hoveredIdx ?? 0]
                if (chosen) {
                  event.preventDefault()
                  onSelect(chosen)
                  setOpen(false)
                }
              }
            }}
          />
          {query ? (
            <button
              type="button"
              className="psearch__close"
              aria-label="清空搜索"
              onClick={event => {
                event.stopPropagation()
                onQueryChange('')
                inputRef.current?.focus()
              }}
            >
              <X size={13} />
            </button>
          ) : (
            shortcut && <kbd className="psearch__kbd">Ctrl K</kbd>
          )}
        </div>
      </div>

      <AnimatePresence>
        {open && (
          <motion.div
            className="psearch__popover"
            style={{ borderRadius: radius }}
            initial={reduced ? { opacity: 1 } : { opacity: 0, y: -6, scale: 0.985 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={reduced ? { opacity: 0 } : { opacity: 0, y: -4, scale: 0.99 }}
            transition={reduced ? { duration: 0.01 } : { duration: 0.22, ease: glideEase }}
          >
            <div className="psearch__panel" style={{ borderRadius: Math.max(8, radius - 6) }}>
              <div className="psearch__head">
                <span className="psearch__head-label">{heading}</span>
                {query && (
                  <button
                    type="button"
                    className="psearch__action"
                    onClick={() => onQueryChange('')}
                  >
                    重置筛选
                  </button>
                )}
              </div>

              {filtered.length === 0 ? (
                <div className="psearch__empty">{emptyText}</div>
              ) : (
                <ul
                  className="psearch__list"
                  role="listbox"
                  aria-label={heading}
                  onMouseLeave={() => setHoveredIdx(null)}
                >
                  {hoveredIdx !== null && hoveredIdx < filtered.length && (
                    <motion.div
                      className="psearch__sheet"
                      aria-hidden="true"
                      style={{ height: ROW_H }}
                      initial={false}
                      animate={{ y: hoveredIdx * ROW_H }}
                      transition={reduced ? { duration: 0.01 } : { duration: 0.2, ease: glideEase }}
                    />
                  )}
                  {filtered.map((item, idx) => (
                    <li key={item.id}>
                      <button
                        type="button"
                        role="option"
                        aria-selected={hoveredIdx === idx}
                        className="psearch__row"
                        onMouseEnter={() => setHoveredIdx(idx)}
                        onFocus={() => setHoveredIdx(idx)}
                        onClick={() => {
                          onSelect(item)
                          setOpen(false)
                        }}
                      >
                        <span className="psearch__tile" data-tone={item.tileTone ?? 'indigo'}>
                          {item.icon}
                        </span>
                        <span className="psearch__copy">
                          <span className="psearch__title">{item.title}</span>
                          <span className="psearch__sub">{item.subtitle}</span>
                        </span>
                        {item.meta && <span className="psearch__meta">{item.meta}</span>}
                      </button>
                    </li>
                  ))}
                </ul>
              )}

              {categories && categories.length > 0 && onCategoryChange && (
                <div className="psearch__chips" aria-label="快捷分组筛选">
                  {categories.map(cat => (
                    <button
                      key={cat.value}
                      type="button"
                      className="psearch__chip"
                      data-active={activeCategory === cat.value}
                      onClick={() => onCategoryChange(cat.value)}
                    >
                      <span>{cat.label}</span>
                      {cat.count !== undefined && <span>{cat.count}</span>}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  )
}
