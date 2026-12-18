import { AlertTriangle, ArrowLeft } from 'lucide-react'
import { useRouter } from './router'

export function RouteError({
  title,
  message,
  actionLabel = '返回设备总览',
  actionPath = '/',
}: {
  title: string
  message: string
  actionLabel?: string
  actionPath?: string
}) {
  const { navigate } = useRouter()
  return (
    <section className="route-error-panel" role="alert">
      <div className="route-error-icon"><AlertTriangle size={24} aria-hidden="true" /></div>
      <h1>{title}</h1>
      <p>{message}</p>
      <button type="button" className="primary-button" onClick={() => navigate(actionPath)}>
        <ArrowLeft size={16} aria-hidden="true" />
        <span>{actionLabel}</span>
      </button>
    </section>
  )
}
