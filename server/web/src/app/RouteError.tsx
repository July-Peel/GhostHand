import { AlertTriangle, ArrowLeft } from 'lucide-react'
import { useRouter } from './router'
import { MfButton } from '../ui/Primitives'

export function RouteError({
  title,
  message,
  actionLabel = '返回总览',
  actionPath = '/',
}: {
  title: string
  message: string
  actionLabel?: string
  actionPath?: string
}) {
  const { navigate } = useRouter()
  return (
    <div className="flex h-full items-center justify-center p-6">
      <div className="mf-card w-full max-w-[420px] flex flex-col items-center text-center gap-3 py-8">
        <div
          className="flex h-12 w-12 items-center justify-center rounded-full"
          style={{ background: 'var(--mf-warn-bg)', color: 'var(--mf-warn-fg)' }}
        >
          <AlertTriangle size={22} />
        </div>
        <h3 className="m-0 text-[16px] font-bold" style={{ color: 'var(--mf-ink)' }}>{title}</h3>
        <p className="m-0 text-[13px]" style={{ color: 'var(--mf-muted)' }}>{message}</p>
        <MfButton variant="primary" className="mt-2" leftIcon={<ArrowLeft size={15} />} onClick={() => navigate(actionPath)}>
          {actionLabel}
        </MfButton>
      </div>
    </div>
  )
}
