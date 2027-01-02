import { post, request } from '../api'

export type SmsMessage = {
  id: number
  thread_id: number
  address: string
  body: string
  date: number
  msg_type: number
  read: boolean
  sub_id?: number | null
}

export type SmsListResponse = {
  messages: SmsMessage[]
  total: number
  unread_total: number
  offset: number
  limit: number
  has_more: boolean
}

export type SmsSetReadResponse = {
  updated: number
  read: boolean
  ids: number[]
}

export function listDeviceSms(
  deviceId: string,
  csrf: string,
  options?: {
    offset?: number
    limit?: number
    unreadOnly?: boolean
    query?: string
  },
  signal?: AbortSignal,
): Promise<SmsListResponse> {
  return request<SmsListResponse>(`/api/devices/${encodeURIComponent(deviceId)}/sms`, {
    ...post(
      {
        op: 'list',
        offset: options?.offset ?? 0,
        limit: options?.limit ?? 50,
        unread_only: Boolean(options?.unreadOnly),
        query: options?.query?.trim() ?? '',
      },
      csrf,
    ),
    signal,
  })
}

export function setDeviceSmsRead(
  deviceId: string,
  csrf: string,
  ids: number[],
  read: boolean,
): Promise<SmsSetReadResponse> {
  return request<SmsSetReadResponse>(`/api/devices/${encodeURIComponent(deviceId)}/sms`, {
    ...post({ op: 'set_read', ids, read }, csrf),
  })
}
