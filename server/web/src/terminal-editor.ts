import type { TerminalBuffer } from './terminal-buffer'

export type InputMode = 'live' | 'local'
export type InputPhase = 'editing' | 'remote' | 'waiting' | 'fullscreen' | 'secret'

const graphemes = typeof Intl.Segmenter === 'function' ? new Intl.Segmenter(undefined, { granularity: 'grapheme' }) : null
const prompt = /(?:[$#%❯➜λ»›]|^(?:PS )?[A-Za-z]:[^\r\n]*>)\s*$/u
const secret = /(?:password|passphrase|passcode|verification code|one.time code|\bpin\b|密码|口令|验证码)[^:：\r\n]*[:：]\s*$/iu

function preferredMode(deviceID: string): InputMode {
  try {
    if (localStorage.getItem('terminal.input.' + deviceID) === 'local') return 'local'
  } catch { /* Storage may be disabled. */ }
  return 'live'
}

// One editor per WebSocket. Neither the draft nor history survives a reconnect.
export class TerminalEditor {
  mode: InputMode
  phase: InputPhase = 'editing'
  text = ''
  caret = 0
  private history: string[] = []
  private historyIndex = 0
  private savedDraft = ''
  private sawLineBreak = false

  constructor(private deviceID: string) {
    this.mode = preferredMode(deviceID)
  }

  get editing() { return this.mode === 'local' && this.phase === 'editing' }

  setMode(mode: InputMode, buffer: TerminalBuffer) {
    this.mode = mode
    this.clear()
    if (buffer.isAlternateScreen) this.phase = 'fullscreen'
    else if (secret.test(buffer.textBeforeCursor)) this.phase = 'secret'
    else this.phase = 'editing'
    try {
      localStorage.setItem('terminal.input.' + this.deviceID, mode)
    } catch { /* Keep the choice for this session. */ }
  }

  // Completion owns the remote line until Enter/Ctrl+C, even if a candidate
  // list redraws a prompt. Never try to reconstruct a command from shell output.
  waitForPrompt() {
    this.sawLineBreak = false
    this.phase = 'waiting'
  }

  observe(buffer: TerminalBuffer, output: string, pasteModeStarted: boolean) {
    if (this.mode === 'live') return
    if (buffer.isAlternateScreen) {
      this.phase = 'fullscreen'
      this.clear()
      return
    }
    if (this.phase === 'fullscreen') {
      this.phase = 'waiting'
      this.sawLineBreak = true
    }
    // Echoes can arrive split after a '$' or '#' on the submitted line.
    // Only consider a fresh output line or a newly enabled paste mode.
    if (output.includes('\n')) this.sawLineBreak = true
    const line = buffer.textBeforeCursor
    if (secret.test(line)) {
      this.clear()
      this.phase = 'secret'
    } else if ((this.phase === 'waiting' || this.phase === 'secret') &&
        (pasteModeStarted || (this.sawLineBreak && prompt.test(line)))) {
      this.phase = 'editing'
    }
  }

  close() {
    this.history = []
    this.clear()
  }

  clear() {
    this.text = this.savedDraft = ''
    this.caret = 0
    this.historyIndex = this.history.length
  }

  insert(value: string) {
    this.text = this.text.slice(0, this.caret) + value + this.text.slice(this.caret)
    this.caret += value.length
  }

  private browse(step: number) {
    const next = this.historyIndex + step
    if (next < 0 || next > this.history.length) return
    if (this.historyIndex === this.history.length) this.savedDraft = this.text
    this.historyIndex = next
    this.text = this.history[next] ?? this.savedDraft
    this.caret = this.text.length
  }

  edit(key: string, ctrl: boolean) {
    const before = this.text.slice(0, this.caret)
    const after = this.text.slice(this.caret)
    const previous = () => {
      if (ctrl) return before.trimEnd().replace(/\S+$/u, '').length
      return graphemes?.segment(this.text).containing(this.caret - 1)?.index
        ?? this.caret - (Array.from(before).at(-1)?.length ?? 0)
    }
    const next = () => {
      if (ctrl) return this.caret + after.match(/^\s*\S*/u)![0].length
      const part = graphemes?.segment(this.text).containing(this.caret)
      return part ? part.index + part.segment.length : this.caret + (Array.from(after)[0]?.length ?? 0)
    }
    switch (ctrl && key.length === 1 ? 'Ctrl+' + key.toLowerCase() : key) {
      case 'ArrowUp': case 'Ctrl+p': this.browse(-1); break
      case 'ArrowDown': case 'Ctrl+n': this.browse(1); break
      case 'ArrowLeft': this.caret = previous(); break
      case 'ArrowRight': this.caret = next(); break
      case 'Home': case 'Ctrl+a': this.caret = 0; break
      case 'End': case 'Ctrl+e': this.caret = this.text.length; break
      case 'Backspace': case 'Ctrl+w':
        this.caret = previous()
        this.text = this.text.slice(0, this.caret) + after
        break
      case 'Delete': case 'Ctrl+d': this.text = before + this.text.slice(next()); break
      case 'Ctrl+u': this.text = after; this.caret = 0; break
      case 'Ctrl+k': this.text = before; break
      case 'Escape': this.clear(); break
      default: return false
    }
    return true
  }

  submit(completion: boolean, bracketedPaste: boolean) {
    const line = this.text
    let data: string
    if (completion) {
      const left = Array.from(this.text.slice(this.caret)).length
      data = line + '\x1b[D'.repeat(left) + '\t'
    } else {
      if (line && !/^\s/.test(line) && !line.includes('\n') && line !== this.history.at(-1)) {
        this.history.push(line)
        if (this.history.length > 100) this.history.shift()
      }
      data = (/[\n\t]/.test(line) && bracketedPaste
        ? '\x1b[200~' + line + '\x1b[201~'
        : line.replace(/\n/g, '\r')) + '\r'
    }
    this.clear()
    if (completion) this.phase = 'remote'
    else this.waitForPrompt()
    return data
  }
}
