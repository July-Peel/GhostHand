import { useState } from 'react'
import type { FormEvent } from 'react'
import { useMutation } from '@tanstack/react-query'
import {
  Alert,
  Box,
  Button,
  Center,
  Group,
  Paper,
  PasswordInput,
  Stack,
  Text,
  TextInput,
  Title,
} from '@mantine/core'
import { AlertCircle, CheckCircle2, Lock, User } from 'lucide-react'
import { api, errorText } from '../api'
import type { Session } from '../api'
import { Brand, ColorSchemeToggle } from '../main'

export function LoginPage({
  onLogin,
  notice,
}: {
  onLogin: (session: Session) => void
  notice?: string
}) {
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')

  const mutation = useMutation({
    mutationFn: () => api.login(username.trim(), password),
    onSuccess: session => onLogin(session),
  })

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (mutation.isPending || !username.trim() || !password) return
    mutation.mutate()
  }

  return (
    <Box style={{ minHeight: '100dvh', display: 'flex', flexDirection: 'column' }}>
      <Group justify="space-between" px="md" h={56} style={{ borderBottom: '1px solid var(--mantine-color-default-border)' }}>
        <Brand />
        <ColorSchemeToggle />
      </Group>

      <Center flex={1} p="md">
        <Paper withBorder shadow="sm" p="xl" radius="lg" w="100%" maw={400}>
          <Stack gap="lg">
            <Stack gap={4}>
              <Title order={3}>登录 GhostHand</Title>
              <Text size="sm" c="dimmed">输入管理员凭据进入工作台</Text>
            </Stack>

            {notice && (
              <Alert color="teal" icon={<CheckCircle2 size={16} />} variant="light">
                {notice}
              </Alert>
            )}

            <form onSubmit={handleSubmit}>
              <Stack gap="md">
                <TextInput
                  label="用户名"
                  placeholder="admin"
                  leftSection={<User size={16} />}
                  autoComplete="username"
                  maxLength={64}
                  required
                  value={username}
                  onChange={e => setUsername(e.currentTarget.value)}
                  disabled={mutation.isPending}
                />
                <PasswordInput
                  label="密码"
                  placeholder="请输入密码"
                  leftSection={<Lock size={16} />}
                  autoComplete="current-password"
                  maxLength={256}
                  required
                  value={password}
                  onChange={e => setPassword(e.currentTarget.value)}
                  disabled={mutation.isPending}
                />

                {mutation.isError && (
                  <Alert color="red" icon={<AlertCircle size={16} />} variant="light">
                    {errorText(mutation.error)}
                  </Alert>
                )}

                <Button type="submit" fullWidth size="md" loading={mutation.isPending} mt={4}>
                  登录
                </Button>
              </Stack>
            </form>
          </Stack>
        </Paper>
      </Center>
    </Box>
  )
}
