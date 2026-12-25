import { Box } from '@mantine/core'
import type { Command, Device, Session } from '../api'
import { FREE_CHAT_ID } from '../api'
import { Conversation } from '../conversation'
import { deviceDetailPath, deviceMusicPath, deviceProbePath, deviceTerminalPath, useRouter } from '../app/router'

export function ChatPage({
  device,
  devices,
  commands,
  session,
  onBack,
}: {
  device: Device
  devices: Device[]
  commands: Command[]
  session: Session
  onBack?: () => void
}) {
  const { navigate } = useRouter()
  const isFreeChat = device.id === FREE_CHAT_ID

  return (
    <Box h="100%" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
      <Conversation
        key={device.id}
        device={device}
        devices={devices}
        commands={commands}
        session={session}
        opened
        back={() => (onBack ? onBack() : navigate('/'))}
        onOpenDetails={isFreeChat ? undefined : () => navigate(deviceDetailPath(device.id))}
        onOpenProbe={isFreeChat ? undefined : () => navigate(deviceProbePath(device.id))}
        onOpenMusic={isFreeChat ? undefined : () => navigate(deviceMusicPath(device.id))}
        onOpenTerminal={isFreeChat ? undefined : shell => navigate(deviceTerminalPath(device.id, shell))}
      />
    </Box>
  )
}
