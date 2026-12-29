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
  Title,
} from '@mantine/core'
import { AlertCircle, CheckCircle2, Lock } from 'lucide-react'
import { NewPasswordFields, validateNewPassword } from '../security'
import { api, ApiError, errorText } from '../api'
import type { Session } from '../api'
import { Brand, ColorSchemeToggle } from '../main'

export function LoginPage({
  onLogin,
  notice,
}: {
  onLogin: (session: Session) => void
  notice?: string
}) {
  const [upgrade, setUpgrade] = useState(false)
  const [next, setNext] = useState('')
  const [confirm, setConfirm] = useState('')
  const [error, setError] = useState('')
  const [password, setPassword] = useState('')

  const mutation = useMutation({
    mutationFn: () => api.login(password, upgrade ? next : undefined),
    gcTime: 0,
    onError: problem => {
      if (problem instanceof ApiError && problem.status === 409) {
        setUpgrade(true)
      } else {
        setError(errorText(problem))
      }
    },
    onSuccess: session => onLogin(session),
  })

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (mutation.isPending || !password) return
    const issue = upgrade ? validateNewPassword(next, confirm) : ''
    setError(issue)
    if (issue) return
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
              <Text size="sm" c="dimmed">{upgrade ? '原密码需要更新，修改后原有会话和 MCP 令牌将失效。' : '输入访问密码进入工作台'}</Text>
            </Stack>

            {notice && (
              <Alert color="teal" icon={<CheckCircle2 size={16} />} variant="light">
                {notice}
              </Alert>
            )}

            <form onSubmit={handleSubmit}>
              <Stack gap="md">
                <PasswordInput
                  label={upgrade ? '原密码' : '访问密码'}
                  name="password"
                  autoFocus
                  placeholder="请输入密码"
                  leftSection={<Lock size={16} />}
                  autoComplete="current-password"
                  maxLength={256}
                  required
                  value={password}
                  onChange={e => {
                    setPassword(e.currentTarget.value)
                    setError('')
                    if (upgrade) { setUpgrade(false); setNext(''); setConfirm('') }
                  }}
                  disabled={mutation.isPending}
                />

                {upgrade && <NewPasswordFields password={next} confirm={confirm} disabled={mutation.isPending}
                  onPassword={setNext} onConfirm={setConfirm} />}
                {error && (
                  <Alert color="red" icon={<AlertCircle size={16} />} variant="light">
                    {error}
                  </Alert>
                )}

                <Button type="submit" fullWidth size="md" loading={mutation.isPending} mt={4}>
                  {upgrade ? '更新密码并登录' : '登录'}
                </Button>
              </Stack>
            </form>
          </Stack>
        </Paper>
      </Center>
    </Box>
  )
}
