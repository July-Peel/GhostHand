import { createTheme, localStorageColorSchemeManager } from '@mantine/core'

export const colorSchemeManager = localStorageColorSchemeManager({
  key: 'ghosthand-theme',
})

export const theme = createTheme({
  primaryColor: 'indigo',
  defaultRadius: 'md',
  cursorType: 'pointer',
  fontFamily: '"Inter", "PingFang SC", "Microsoft YaHei", system-ui, -apple-system, sans-serif',
  fontFamilyMonospace: '"Cascadia Mono", Consolas, ui-monospace, SFMono-Regular, Menlo, monospace',
  headings: {
    fontFamily: '"Inter", "PingFang SC", "Microsoft YaHei", system-ui, -apple-system, sans-serif',
    fontWeight: '600',
  },
  components: {
    Card: {
      defaultProps: {
        withBorder: true,
        radius: 'md',
      },
    },
    Paper: {
      defaultProps: {
        radius: 'md',
      },
    },
    Modal: {
      defaultProps: {
        centered: true,
        radius: 'md',
        transitionProps: { transition: 'pop', duration: 150 },
      },
    },
    Drawer: {
      defaultProps: {
        transitionProps: { transition: 'slide-right', duration: 180 },
      },
    },
    Menu: {
      defaultProps: {
        shadow: 'md',
        radius: 'md',
        transitionProps: { transition: 'pop-top-right', duration: 130 },
      },
    },
    Tooltip: {
      defaultProps: {
        withArrow: true,
        openDelay: 250,
      },
    },
    Badge: {
      defaultProps: {
        variant: 'light',
      },
    },
  },
})
