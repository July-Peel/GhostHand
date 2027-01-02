import { useEffect, useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ArrowDown, ArrowUp, CalendarDays, ChevronLeft, ChevronRight } from 'lucide-react'
import { errorText } from '../../api'
import { probeService, probeTrafficCalendarKey } from '../../services/probes'
import type { TrafficDay } from '../../services/probes'
import { formatBytesAuto } from '../devices/DeviceCard'
import { MfAlert, MfBadge, MfButton, MfSpinner } from '../../ui/Primitives'

const WEEKDAYS = ['一', '二', '三', '四', '五', '六', '日']

function shiftMonthKey(month: string, delta: number): string {
  const [yStr, mStr] = month.split('-')
  const year = Number(yStr)
  const monthIdx = Number(mStr) - 1
  if (!Number.isFinite(year) || !Number.isFinite(monthIdx)) return month
  const d = new Date(Date.UTC(year, monthIdx + delta, 1))
  const nextY = d.getUTCFullYear()
  const nextM = String(d.getUTCMonth() + 1).padStart(2, '0')
  return `${nextY}-${nextM}`
}

function formatMonthTitle(month: string): string {
  const [y, m] = month.split('-')
  if (!y || !m) return month
  return `${y} 年 ${Number(m)} 月`
}

function parseBytes(raw: string | null | undefined): number {
  if (!raw) return 0
  const n = Number(raw)
  return Number.isFinite(n) && n >= 0 ? n : 0
}

function buildMonthGrid(month: string): { leadingBlanks: number; days: string[] } {
  const [yStr, mStr] = month.split('-')
  const year = Number(yStr)
  const m = Number(mStr)
  if (!Number.isFinite(year) || !Number.isFinite(m) || m < 1 || m > 12) {
    return { leadingBlanks: 0, days: [] }
  }
  // Monday-first offset: JS getUTCDay() returns 0=Sun..6=Sat -> Mon=0..Sun=6
  const firstDow = new Date(Date.UTC(year, m - 1, 1)).getUTCDay()
  const leadingBlanks = (firstDow + 6) % 7
  const totalDays = new Date(Date.UTC(year, m, 0)).getUTCDate()
  const days: string[] = []
  for (let d = 1; d <= totalDays; d++) {
    days.push(`${yStr}-${mStr}-${String(d).padStart(2, '0')}`)
  }
  return { leadingBlanks, days }
}

export function TrafficCalendar({
  deviceId,
  enabled,
}: {
  deviceId: string
  enabled: boolean
}) {
  const [requestedMonth, setRequestedMonth] = useState<string>('')
  const [selectedDay, setSelectedDay] = useState<string | null>(null)

  useEffect(() => {
    setRequestedMonth('')
    setSelectedDay(null)
  }, [deviceId])

  const calendarQuery = useQuery({
    queryKey: probeTrafficCalendarKey(deviceId, requestedMonth || 'current'),
    queryFn: ({ signal }) =>
      probeService.getTrafficCalendar(deviceId, requestedMonth || undefined, signal),
    enabled,
    retry: false,
  })

  const data = calendarQuery.data
  const activeMonth = data?.month ?? requestedMonth
  const currentServerMonth = data ? data.today.slice(0, 7) : ''
  const isAtCurrentMonth = !activeMonth || !currentServerMonth || activeMonth >= currentServerMonth

  const dayMap = useMemo(() => {
    const map = new Map<string, TrafficDay>()
    for (const item of data?.days ?? []) {
      map.set(item.day, item)
    }
    return map
  }, [data])

  const grid = useMemo(
    () => (activeMonth ? buildMonthGrid(activeMonth) : { leadingBlanks: 0, days: [] }),
    [activeMonth],
  )

  const monthRx = parseBytes(data?.month_rx_bytes)
  const monthTx = parseBytes(data?.month_tx_bytes)
  const monthTotal = monthRx + monthTx
  const todayRx = parseBytes(data?.today_rx_bytes)
  const todayTx = parseBytes(data?.today_tx_bytes)
  const totalRx = parseBytes(data?.total_rx_bytes)
  const totalTx = parseBytes(data?.total_tx_bytes)

  const { maxDayTotal, activeDaysCount } = useMemo(() => {
    let maxVal = 0
    let count = 0
    for (const item of data?.days ?? []) {
      const sum = parseBytes(item.rx_bytes) + parseBytes(item.tx_bytes)
      if (sum > 0) {
        count++
        if (sum > maxVal) maxVal = sum
      }
    }
    return { maxDayTotal: maxVal, activeDaysCount: count }
  }, [data])

  const effectiveSelectedDay = useMemo(() => {
    if (selectedDay && activeMonth && selectedDay.startsWith(activeMonth)) return selectedDay
    if (data && data.today.startsWith(data.month)) return data.today
    return data?.days.at(-1)?.day ?? null
  }, [selectedDay, activeMonth, data])

  const selectedEntry = effectiveSelectedDay ? dayMap.get(effectiveSelectedDay) ?? null : null
  const selectedRx = parseBytes(selectedEntry?.rx_bytes)
  const selectedTx = parseBytes(selectedEntry?.tx_bytes)
  const selectedSum = selectedRx + selectedTx
  const selectedSharePct = monthTotal > 0 ? (selectedSum / monthTotal) * 100 : 0

  return (
    <div className="mf-card flex flex-col gap-4">
      <div className="flex items-center justify-between gap-3 flex-wrap">
        <div className="flex items-center gap-2 flex-wrap">
          <CalendarDays size={16} style={{ color: 'var(--mf-accent)' }} />
          <h2 className="m-0 text-[15px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
            流量日历
          </h2>
          <span className="text-[12px]" style={{ color: 'var(--mf-muted)' }}>
            按服务端本地自然日 / 自然月持久化统计
          </span>
        </div>

        <div className="flex items-center gap-1.5 flex-none">
          <button
            type="button"
            className="mf-icon-btn sm"
            title="上个月"
            aria-label="上个月"
            disabled={!activeMonth || calendarQuery.isFetching}
            onClick={() => activeMonth && setRequestedMonth(shiftMonthKey(activeMonth, -1))}
          >
            <ChevronLeft size={15} />
          </button>
          <span
            className="min-w-[104px] text-center text-[13px] font-semibold tabular-nums"
            style={{ color: 'var(--mf-ink)' }}
          >
            {activeMonth ? formatMonthTitle(activeMonth) : '加载中…'}
          </span>
          <button
            type="button"
            className="mf-icon-btn sm"
            title="下个月"
            aria-label="下个月"
            disabled={isAtCurrentMonth || calendarQuery.isFetching}
            onClick={() => activeMonth && setRequestedMonth(shiftMonthKey(activeMonth, 1))}
          >
            <ChevronRight size={15} />
          </button>
          {!isAtCurrentMonth && (
            <MfButton
              size="xs"
              variant="ghost"
              onClick={() => setRequestedMonth('')}
            >
              本月
            </MfButton>
          )}
        </div>
      </div>

      {calendarQuery.isPending && (
        <div className="py-10 flex items-center justify-center gap-2 text-[13px]" style={{ color: 'var(--mf-muted)' }}>
          <MfSpinner size={18} />
          <span>正在加载流量日历…</span>
        </div>
      )}

      {calendarQuery.isError && (
        <MfAlert tone="danger">{errorText(calendarQuery.error)}</MfAlert>
      )}

      {data && (
        <>
          <div className="grid grid-cols-2 lg:grid-cols-4 gap-2.5 tabular-nums">
            <div className="mf-card-subtle flex flex-col gap-0.5">
              <div className="text-[11.5px] inline-flex items-center gap-1" style={{ color: 'var(--mf-muted)' }}>
                <ArrowDown size={11} style={{ color: 'var(--mf-down)' }} />
                <span>本月下行</span>
              </div>
              <div className="text-[15px] font-semibold" style={{ color: 'var(--mf-down)' }}>
                {formatBytesAuto(monthRx)}
              </div>
              <div className="text-[11px]" style={{ color: 'var(--mf-muted)' }}>
                今日 {formatBytesAuto(todayRx)}
              </div>
            </div>

            <div className="mf-card-subtle flex flex-col gap-0.5">
              <div className="text-[11.5px] inline-flex items-center gap-1" style={{ color: 'var(--mf-muted)' }}>
                <ArrowUp size={11} style={{ color: 'var(--mf-up)' }} />
                <span>本月上行</span>
              </div>
              <div className="text-[15px] font-semibold" style={{ color: 'var(--mf-up)' }}>
                {formatBytesAuto(monthTx)}
              </div>
              <div className="text-[11px]" style={{ color: 'var(--mf-muted)' }}>
                今日 {formatBytesAuto(todayTx)}
              </div>
            </div>

            <div className="mf-card-subtle flex flex-col gap-0.5">
              <div className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>本月总流量</div>
              <div className="text-[15px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                {formatBytesAuto(monthTotal)}
              </div>
              <div className="text-[11px]" style={{ color: 'var(--mf-muted)' }}>
                {activeDaysCount > 0 ? `日均 ${formatBytesAuto(monthTotal / activeDaysCount)}` : '暂无记录'}
              </div>
            </div>

            <div className="mf-card-subtle flex flex-col gap-0.5">
              <div className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>历史累计总量</div>
              <div className="text-[15px] font-semibold" style={{ color: 'var(--mf-ink)' }}>
                {formatBytesAuto(totalRx + totalTx)}
              </div>
              <div className="text-[11px] truncate" style={{ color: 'var(--mf-muted)' }} title={`↓ ${formatBytesAuto(totalRx)} · ↑ ${formatBytesAuto(totalTx)}`}>
                ↓ {formatBytesAuto(totalRx)} · ↑ {formatBytesAuto(totalTx)}
              </div>
            </div>
          </div>

          <div className="flex flex-col gap-1.5">
            <div className="grid grid-cols-7 gap-1.5 text-center text-[11.5px] font-medium" style={{ color: 'var(--mf-muted)' }}>
              {WEEKDAYS.map(day => (
                <div key={day} className="py-1">周{day}</div>
              ))}
            </div>

            <div className="grid grid-cols-7 gap-1.5 tabular-nums">
              {Array.from({ length: grid.leadingBlanks }).map((_, idx) => (
                <div key={`blank-${idx}`} className="min-h-[68px] rounded-[10px]" />
              ))}

              {grid.days.map(dayKey => {
                const entry = dayMap.get(dayKey)
                const rx = parseBytes(entry?.rx_bytes)
                const tx = parseBytes(entry?.tx_bytes)
                const sum = rx + tx
                const isToday = dayKey === data.today
                const isFuture = dayKey > data.today
                const isSelected = dayKey === effectiveSelectedDay
                const dayNum = Number(dayKey.slice(8, 10))
                const ratio = maxDayTotal > 0 && sum > 0 ? sum / maxDayTotal : 0
                const tintAlpha = ratio > 0 ? (0.06 + ratio * 0.16).toFixed(3) : null

                return (
                  <button
                    key={dayKey}
                    type="button"
                    disabled={isFuture}
                    onClick={() => setSelectedDay(dayKey)}
                    title={
                      sum > 0
                        ? `${dayKey}\n下行: ${formatBytesAuto(rx)}\n上行: ${formatBytesAuto(tx)}\n合计: ${formatBytesAuto(sum)}`
                        : `${dayKey} 无流量记录`
                    }
                    className="min-h-[68px] rounded-[10px] border p-1.5 sm:p-2 flex flex-col justify-between text-left transition-all cursor-pointer disabled:cursor-default disabled:opacity-40"
                    style={{
                      borderColor: isSelected
                        ? 'var(--mf-accent)'
                        : isToday
                          ? 'var(--mf-border-strong)'
                          : 'var(--mf-border)',
                      background: tintAlpha
                        ? `rgba(24, 163, 186, ${tintAlpha})`
                        : 'var(--mf-card-subtle)',
                      boxShadow: isSelected ? '0 0 0 1px var(--mf-accent)' : undefined,
                    }}
                  >
                    <div className="flex items-center justify-between gap-1">
                      <span
                        className="text-[12px] font-semibold leading-none"
                        style={{ color: isToday ? 'var(--mf-accent)' : 'var(--mf-ink)' }}
                      >
                        {dayNum}
                      </span>
                      {isToday && (
                        <span
                          className="text-[9.5px] font-semibold px-1 py-0.5 rounded leading-none"
                          style={{ background: 'var(--mf-info-bg)', color: 'var(--mf-info-fg)' }}
                        >
                          今日
                        </span>
                      )}
                    </div>

                    {sum > 0 ? (
                      <div className="flex flex-col gap-0.5 mt-1 leading-tight">
                        <div className="text-[10.5px] truncate" style={{ color: 'var(--mf-down)' }}>
                          ↓ {formatBytesAuto(rx)}
                        </div>
                        <div className="text-[10.5px] truncate" style={{ color: 'var(--mf-up)' }}>
                          ↑ {formatBytesAuto(tx)}
                        </div>
                      </div>
                    ) : (
                      <div className="text-[10.5px] mt-auto" style={{ color: 'var(--mf-muted)', opacity: 0.65 }}>
                        —
                      </div>
                    )}
                  </button>
                )
              })}
            </div>
          </div>

          {effectiveSelectedDay && (
            <div
              className="flex items-center justify-between gap-3 flex-wrap rounded-[10px] border px-3 py-2 text-[12.5px] tabular-nums"
              style={{ borderColor: 'var(--mf-border)', background: 'var(--mf-card-subtle)' }}
            >
              <div className="flex items-center gap-2 flex-wrap">
                <MfBadge tone={effectiveSelectedDay === data.today ? 'info' : 'muted'} size="sm">
                  {effectiveSelectedDay}
                </MfBadge>
                <span style={{ color: 'var(--mf-down)' }}>↓ 下行 {formatBytesAuto(selectedRx)}</span>
                <span style={{ color: 'var(--mf-up)' }}>↑ 上行 {formatBytesAuto(selectedTx)}</span>
                <span className="font-semibold" style={{ color: 'var(--mf-ink)' }}>
                  合计 {formatBytesAuto(selectedSum)}
                </span>
              </div>
              {monthTotal > 0 && (
                <span className="text-[11.5px]" style={{ color: 'var(--mf-muted)' }}>
                  占本月 {selectedSharePct.toFixed(1)}%
                </span>
              )}
            </div>
          )}
        </>
      )}
    </div>
  )
}
