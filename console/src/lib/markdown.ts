import MarkdownIt from 'markdown-it'
import katex from 'katex'

const MAX_HIGHLIGHT_CHARS = 32_000

function escapeHtml(s: string): string {
  return s.replace(
    /[&<>"']/g,
    (c) =>
      ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string,
  )
}

function tok(cls: string, raw: string): string {
  return `<span class="tok-${cls}">${escapeHtml(raw)}</span>`
}

const LANG_ALIASES: Record<string, string> = {
  rs: 'rust',
  rust: 'rust',
  py: 'python',
  python: 'python',
  js: 'ts',
  jsx: 'ts',
  javascript: 'ts',
  ts: 'ts',
  tsx: 'ts',
  typescript: 'ts',
  c: 'c',
  h: 'c',
  cpp: 'c',
  'c++': 'c',
  cc: 'c',
  cxx: 'c',
  hpp: 'c',
  go: 'go',
  golang: 'go',
  jl: 'julia',
  julia: 'julia',
  sh: 'bash',
  bash: 'bash',
  zsh: 'bash',
  shell: 'bash',
  json: 'json',
  toml: 'toml',
  yaml: 'yaml',
  yml: 'yaml',
  sql: 'sql',
  tex: 'latex',
  latex: 'latex',
  typ: 'typst',
  typst: 'typst',
  diff: 'diff',
  patch: 'diff',
}

const KEYWORDS: Record<string, Set<string>> = {
  rust: new Set([
    'as', 'async', 'await', 'break', 'const', 'continue', 'crate', 'dyn', 'else',
    'enum', 'extern', 'false', 'fn', 'for', 'if', 'impl', 'in', 'let', 'loop',
    'match', 'mod', 'move', 'mut', 'pub', 'ref', 'return', 'self', 'Self', 'static',
    'struct', 'super', 'trait', 'true', 'type', 'unsafe', 'use', 'where', 'while',
  ]),
  python: new Set([
    'and', 'as', 'assert', 'async', 'await', 'break', 'class', 'continue', 'def',
    'del', 'elif', 'else', 'except', 'False', 'finally', 'for', 'from', 'global',
    'if', 'import', 'in', 'is', 'lambda', 'None', 'nonlocal', 'not', 'or', 'pass',
    'raise', 'return', 'True', 'try', 'while', 'with', 'yield', 'match', 'case',
  ]),
  ts: new Set([
    'as', 'async', 'await', 'break', 'case', 'catch', 'class', 'const', 'continue',
    'default', 'delete', 'do', 'else', 'enum', 'export', 'extends', 'false',
    'finally', 'for', 'from', 'function', 'if', 'implements', 'import', 'in',
    'instanceof', 'interface', 'let', 'new', 'null', 'of', 'private', 'protected',
    'public', 'readonly', 'return', 'static', 'super', 'switch', 'this', 'throw',
    'true', 'try', 'type', 'typeof', 'undefined', 'var', 'void', 'while', 'yield',
  ]),
  c: new Set([
    'auto', 'bool', 'break', 'case', 'catch', 'char', 'class', 'const', 'constexpr',
    'continue', 'default', 'delete', 'do', 'double', 'else', 'enum', 'explicit',
    'extern', 'false', 'float', 'for', 'goto', 'if', 'inline', 'int', 'long',
    'namespace', 'new', 'noexcept', 'nullptr', 'operator', 'override', 'private',
    'protected', 'public', 'return', 'short', 'signed', 'sizeof', 'static', 'struct',
    'switch', 'template', 'this', 'throw', 'true', 'try', 'typedef', 'typename',
    'union', 'unsigned', 'using', 'virtual', 'void', 'volatile', 'while',
  ]),
  go: new Set([
    'break', 'case', 'chan', 'const', 'continue', 'default', 'defer', 'else',
    'fallthrough', 'false', 'for', 'func', 'go', 'goto', 'if', 'import', 'interface',
    'map', 'nil', 'package', 'range', 'return', 'select', 'struct', 'switch', 'true',
    'type', 'var',
  ]),
  julia: new Set([
    'abstract', 'baremodule', 'begin', 'break', 'catch', 'const', 'continue', 'do',
    'else', 'elseif', 'end', 'export', 'false', 'finally', 'for', 'function',
    'global', 'if', 'import', 'in', 'isa', 'let', 'local', 'macro', 'module',
    'mutable', 'nothing', 'primitive', 'quote', 'return', 'struct', 'true', 'try',
    'using', 'where', 'while',
  ]),
  bash: new Set([
    'case', 'do', 'done', 'elif', 'else', 'esac', 'export', 'false', 'fi', 'for',
    'function', 'if', 'in', 'local', 'readonly', 'return', 'set', 'then', 'true',
    'unset', 'until', 'while',
  ]),
  sql: new Set([
    'add', 'all', 'alter', 'and', 'as', 'asc', 'begin', 'between', 'by', 'case',
    'commit', 'create', 'default', 'delete', 'desc', 'distinct', 'drop', 'else',
    'end', 'exists', 'foreign', 'from', 'group', 'having', 'in', 'index', 'inner',
    'insert', 'into', 'is', 'join', 'key', 'left', 'limit', 'not', 'null', 'offset',
    'on', 'or', 'order', 'outer', 'pragma', 'primary', 'references', 'rollback',
    'select', 'set', 'table', 'then', 'transaction', 'union', 'unique', 'update',
    'values', 'when', 'where',
  ]),
  typst: new Set([
    'and', 'as', 'auto', 'break', 'context', 'continue', 'else', 'false', 'for',
    'if', 'import', 'in', 'include', 'let', 'none', 'not', 'or', 'return', 'set',
    'show', 'true', 'while',
  ]),
}

const RUST_PRIMITIVES = new Set([
  'bool', 'char', 'str', 'i8', 'i16', 'i32', 'i64', 'i128', 'isize',
  'u8', 'u16', 'u32', 'u64', 'u128', 'usize', 'f32', 'f64',
])

function highlightDiff(code: string): string {
  return code
    .split('\n')
    .map((line) => {
      if (line.startsWith('+++') || line.startsWith('---') || line.startsWith('@@')) {
        return tok('meta', line)
      }
      if (line.startsWith('+')) return tok('add', line)
      if (line.startsWith('-')) return tok('del', line)
      return escapeHtml(line)
    })
    .join('\n')
}

function highlightCode(code: string, rawLang: string): string {
  if (!code || code.length > MAX_HIGHLIGHT_CHARS) return escapeHtml(code)
  const lang = LANG_ALIASES[rawLang.trim().toLowerCase().split(/\s+/)[0] ?? '']
  if (!lang) return escapeHtml(code)
  if (lang === 'diff') return highlightDiff(code)

  if (lang === 'latex') {
    const re = /(%[^\n]*)|(\\[a-zA-Z@]+)|(\\[%$&#_{}~^])|(\b\d+(?:\.\d+)?\b)/g
    let out = ''
    let last = 0
    for (const m of code.matchAll(re)) {
      const idx = m.index ?? 0
      if (idx > last) out += escapeHtml(code.slice(last, idx))
      if (m[1]) out += tok('cmt', m[1])
      else if (m[2] || m[3]) out += tok('kw', m[0])
      else if (m[4]) out += tok('num', m[4])
      last = idx + m[0].length
    }
    return out + escapeHtml(code.slice(last))
  }

  if (lang === 'json' || lang === 'toml' || lang === 'yaml') {
    const re =
      lang === 'json'
        ? /("(?:\\.|[^"\\])*")(\s*:)?|\b(true|false|null)\b|(-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b)/g
        : /(#[^\n]*)|(^\[[^\]]+\])|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')|(^[\t ]*[A-Za-z0-9_.-]+(?=\s*[=:]))|\b(true|false|null|yes|no)\b|(-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b)/gm
    let out = ''
    let last = 0
    for (const m of code.matchAll(re)) {
      const idx = m.index ?? 0
      if (idx > last) out += escapeHtml(code.slice(last, idx))
      if (lang === 'json') {
        if (m[1]) {
          out += m[2] ? tok('attr', m[1]) + escapeHtml(m[2]) : tok('str', m[1])
        } else if (m[3]) out += tok('kw', m[3])
        else if (m[4]) out += tok('num', m[4])
      } else {
        if (m[1]) out += tok('cmt', m[1])
        else if (m[2]) out += tok('type', m[2])
        else if (m[3]) out += tok('str', m[3])
        else if (m[4]) out += tok('attr', m[4])
        else if (m[5]) out += tok('kw', m[5])
        else if (m[6]) out += tok('num', m[6])
      }
      last = idx + m[0].length
    }
    return out + escapeHtml(code.slice(last))
  }

  const usesHashComment = lang === 'python' || lang === 'bash' || lang === 'julia'
  const usesDashComment = lang === 'sql'
  const kwSet = KEYWORDS[lang]
  const tokenRe = usesDashComment
    ? /(--[^\n]*|\/\*[\s\S]*?\*\/)|('(?:''|[^'])*'|"(?:\\.|[^"\\])*")|\b(\d+(?:\.\d+)?)\b|\b([A-Za-z_]\w*)\b/g
    : usesHashComment
      ? /(#[^\n]*)|("""[\s\S]*?"""|'''[\s\S]*?'''|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')|(@[A-Za-z_]\w*|\$\{?[A-Za-z_]\w*\}?)|(\b0[xXoObB][0-9a-fA-F_]+\b|\b\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?\b)|\b([A-Za-z_]\w*)(?=\s*\()|\b([A-Za-z_]\w*)\b/g
      : /(\/\/[^\n]*|\/\*[\s\S]*?\*\/)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|(#!?\[[^\]]*\]|@[A-Za-z_]\w*|#[A-Za-z_][\w-]*)|(\b0[xXoObB][0-9a-fA-F_]+\b|\b\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?\b)|\b([A-Za-z_]\w*!)(?=\s*[(\[{])|\b([A-Za-z_]\w*)(?=\s*\()|\b([A-Za-z_]\w*)\b/g

  let out = ''
  let last = 0
  for (const m of code.matchAll(tokenRe)) {
    const idx = m.index ?? 0
    if (idx > last) out += escapeHtml(code.slice(last, idx))
    if (usesDashComment) {
      if (m[1]) out += tok('cmt', m[1])
      else if (m[2]) out += tok('str', m[2])
      else if (m[3]) out += tok('num', m[3])
      else if (m[4]) {
        out += kwSet?.has(m[4].toLowerCase()) ? tok('kw', m[4]) : escapeHtml(m[4])
      }
    } else if (usesHashComment) {
      if (m[1]) out += tok('cmt', m[1])
      else if (m[2]) out += tok('str', m[2])
      else if (m[3]) out += tok('attr', m[3])
      else if (m[4]) out += tok('num', m[4])
      else if (m[5]) out += kwSet?.has(m[5]) ? tok('kw', m[5]) : tok('fn', m[5])
      else if (m[6]) {
        if (kwSet?.has(m[6])) out += tok('kw', m[6])
        else if (/^[A-Z][A-Za-z0-9_]*$/.test(m[6])) out += tok('type', m[6])
        else out += escapeHtml(m[6])
      }
    } else {
      if (m[1]) out += tok('cmt', m[1])
      else if (m[2]) out += tok('str', m[2])
      else if (m[3]) out += tok('attr', m[3])
      else if (m[4]) out += tok('num', m[4])
      else if (m[5]) out += tok('fn', m[5])
      else if (m[6]) out += kwSet?.has(m[6]) ? tok('kw', m[6]) : tok('fn', m[6])
      else if (m[7]) {
        if (kwSet?.has(m[7])) out += tok('kw', m[7])
        else if (
          (lang === 'rust' && RUST_PRIMITIVES.has(m[7])) ||
          /^[A-Z][A-Za-z0-9_]*$/.test(m[7])
        ) {
          out += tok('type', m[7])
        } else {
          out += escapeHtml(m[7])
        }
      }
    }
    last = idx + m[0].length
  }
  return out + escapeHtml(code.slice(last))
}

/**
 * Markdown renderer for message bodies, which arrive as raw markdown. Output is
 * NOT sanitized — every caller must feed it through sanitizeHtml, which stays
 * the single choke point for HTML entering the DOM. Raw HTML in the source is
 * disabled outright.
 */
const md = new MarkdownIt({
  html: false,
  linkify: true,
  breaks: true,
  highlight: highlightCode,
})

function renderTex(tex: string, displayMode: boolean): string {
  // maxSize/maxExpand bound what a hostile message can make the layout do:
  // `\rule{100000em}{100000em}` would otherwise paint a page-sized block, and
  // a self-referential `\def` would spin the renderer.
  return katex.renderToString(tex.trim(), {
    throwOnError: false,
    displayMode,
    maxSize: 500,
    maxExpand: 1000,
  })
}

const MATH_ENV_OPEN_RE =
  /^\\begin\{(equation\*?|align\*?|aligned|gather\*?|multline\*?|cases|pmatrix|bmatrix|vmatrix|matrix|array)\}/

function getBlockLine(
  state: { src: string; bMarks: number[]; tShift: number[]; eMarks: number[] },
  line: number,
): string {
  const pos = state.bMarks[line] + state.tShift[line]
  const max = state.eMarks[line]
  return state.src.slice(pos, max)
}

// Display math blocks: `$$…$$`, `\[…\]`, and bare `\begin{equation|align|…}…\end{…}`.
md.block.ruler.before('fence', 'math_block', (state, start, end, silent) => {
  const first = getBlockLine(state, start).trim()
  let closeToken: string | null = null
  let openLen = 0
  let includeEnv = false

  if (first.startsWith('$$')) {
    closeToken = '$$'
    openLen = 2
  } else if (first.startsWith('\\[')) {
    closeToken = '\\]'
    openLen = 2
  } else {
    const envMatch = MATH_ENV_OPEN_RE.exec(first)
    if (envMatch) {
      closeToken = `\\end{${envMatch[1]}}`
      includeEnv = true
    }
  }
  if (!closeToken) return false

  let last = start
  let content = ''
  if (!includeEnv && first.length > openLen && first.endsWith(closeToken)) {
    const firstClose = findClosingDelimiter(first, openLen, closeToken)
    if (firstClose !== first.length - closeToken.length) {
      // Multiple inline math expressions on one line (e.g. `\[x\] and \[y\]`):
      // let the inline parser handle each expression separately.
      return false
    }
    content = first.slice(openLen, -closeToken.length)
  } else if (includeEnv && first.endsWith(closeToken)) {
    content = first
  } else {
    let found = false
    const lines: string[] = [includeEnv ? first : first.slice(openLen)]
    for (last = start + 1; last < end; last += 1) {
      const l = getBlockLine(state, last)
      const trimmed = l.trim()
      if (trimmed.endsWith(closeToken)) {
        lines.push(includeEnv ? trimmed : trimmed.slice(0, -closeToken.length))
        found = true
        break
      }
      lines.push(l)
    }
    if (!found) return false
    content = lines.join('\n')
  }

  if (silent) return true
  const token = state.push('math_block', 'div', 0)
  token.content = content
  token.map = [start, last + 1]
  state.line = last + 1
  return true
})
md.renderer.rules.math_block = (tokens, i) => renderTex(tokens[i].content, true)

function findClosingDelimiter(src: string, from: number, delim: string): number {
  let pos = from
  while (pos < src.length) {
    const idx = src.indexOf(delim, pos)
    if (idx < 0) return -1
    // Count preceding backslashes to ensure the delimiter itself is not escaped.
    let slashes = 0
    for (let j = idx - 1; j >= from && src[j] === '\\'; j -= 1) slashes += 1
    if (slashes % 2 === 0) return idx
    pos = idx + 1
  }
  return -1
}

// Inline math: `$…$`, `\(…\)`, inline `$$…$$`, and inline `\[…\]`.
// Registered BEFORE `escape` so `\(` and `\[` are recognized before markdown-it
// strips the leading backslash.
md.inline.ruler.before('escape', 'math_inline', (state, silent) => {
  const src = state.src
  const pos = state.pos

  // \( ... \) inline math
  if (src[pos] === '\\' && src[pos + 1] === '(') {
    const close = findClosingDelimiter(src, pos + 2, '\\)')
    if (close < 0) return false
    const content = src.slice(pos + 2, close)
    if (!content.trim()) return false
    if (!silent) {
      const token = state.push('math_inline', 'span', 0)
      token.content = content
    }
    state.pos = close + 2
    return true
  }

  // \[ ... \] inline display math (when placed inside a paragraph)
  if (src[pos] === '\\' && src[pos + 1] === '[') {
    const close = findClosingDelimiter(src, pos + 2, '\\]')
    if (close < 0) return false
    const content = src.slice(pos + 2, close)
    if (!content.trim()) return false
    if (!silent) {
      const token = state.push('math_block', 'div', 0)
      token.content = content
    }
    state.pos = close + 2
    return true
  }

  if (src[pos] !== '$') return false

  // Inline $$ ... $$ display math inside a paragraph
  if (src[pos + 1] === '$') {
    const close = findClosingDelimiter(src, pos + 2, '$$')
    if (close < 0) return false
    const content = src.slice(pos + 2, close)
    if (!content.trim()) return false
    if (!silent) {
      const token = state.push('math_block', 'div', 0)
      token.content = content
    }
    state.pos = close + 2
    return true
  }

  // Single-dollar inline math `$…$` with Pandoc currency guard (`$5 and $10`).
  const close = findClosingDelimiter(src, pos + 1, '$')
  if (close < 0) return false
  const content = src.slice(pos + 1, close)
  if (content.length === 0 || /^\s|\s$/.test(content)) return false
  const nextChar = src[close + 1]
  if (nextChar && /[0-9]/.test(nextChar)) return false
  if (!silent) {
    const token = state.push('math_inline', 'span', 0)
    token.content = content
  }
  state.pos = close + 1
  return true
})
md.renderer.rules.math_inline = (tokens, i) => renderTex(tokens[i].content, false)

export function renderMarkdown(source: string): string {
  return md.render(source)
}
