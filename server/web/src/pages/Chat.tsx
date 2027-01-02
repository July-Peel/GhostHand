import type { Command, Device, Session } from '../api'
import { FREE_CHAT_ID } from '../api'
import { Conversation } from '../conversation'
import { deviceDetailPath, deviceMusicPath, deviceProbePath, deviceTerminalPath, useRouter } from '../app/router'

export function ChatPage({
  device,
  devices,
  commands,
  session,
  headerSlot,
  onBack,
}: {
  device: Device
  devices: Device[]
  commands: Command[]
  session: Session
  headerSlot?: HTMLDivElement | null
  onBack?: () => void
}) {
  const { navigate } = useRouter()
  const isFreeChat = device.id === FREE_CHAT_ID

  return (
    <div className="flex h-full min-h-0 flex-col">
      <Conversation
        key={device.id}
        device={device}
        devices={devices}
        commands={commands}
        session={session}
        opened
        headerSlot={isFreeChat ? null : headerSlot}
        back={() => (onBack ? onBack() : navigate('/'))}
        onOpenDetails={isFreeChat ? undefined : () => navigate(deviceDetailPath(device.id))}
        onOpenProbe={isFreeChat ? undefined : () => navigate(deviceProbePath(device.id))}
        onOpenMusic={isFreeChat ? undefined : () => navigate(deviceMusicPath(device.id))}
        onOpenTerminal={isFreeChat ? undefined : shell => navigate(deviceTerminalPath(device.id, shell))}
      />
    </div>
  )
}
