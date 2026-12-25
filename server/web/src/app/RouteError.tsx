import { Button, Center, Paper, Stack, Text, ThemeIcon, Title } from '@mantine/core'
import { AlertTriangle, ArrowLeft } from 'lucide-react'
import { useRouter } from './router'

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
    <Center h="100%" p="md">
      <Paper withBorder p="xl" radius="md" maw={420} w="100%">
        <Stack align="center" gap="sm" ta="center">
          <ThemeIcon size={44} radius="xl" variant="light" color="yellow">
            <AlertTriangle size={22} />
          </ThemeIcon>
          <Title order={4}>{title}</Title>
          <Text size="sm" c="dimmed">{message}</Text>
          <Button mt="xs" leftSection={<ArrowLeft size={15} />} onClick={() => navigate(actionPath)}>
            {actionLabel}
          </Button>
        </Stack>
      </Paper>
    </Center>
  )
}
