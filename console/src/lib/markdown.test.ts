import { renderMarkdown } from './markdown'

test('renders CommonMark basics', () => {
  const html = renderMarkdown('# Hi\n\n**bold** and `code`')
  expect(html).toContain('<h1>')
  expect(html).toContain('<strong>bold</strong>')
  expect(html).toContain('<code>code</code>')
})

test('renders tables and fenced code', () => {
  expect(renderMarkdown('| a | b |\n|---|---|\n| 1 | 2 |')).toContain('<table>')
  expect(renderMarkdown('```py\nx = 1\n```')).toContain('<pre>')
})

test('renders inline and display math via KaTeX across $, $$, \\(...\\), \\[...\\], and environments', () => {
  expect(renderMarkdown('Euler: $e^{i\\pi}+1=0$')).toContain('katex')
  expect(renderMarkdown('Dirac: \\(H|\\psi\\rangle = E|\\psi\\rangle\\)')).toContain('katex')
  expect(renderMarkdown('$$\\int_0^1 x\\,dx$$')).toContain('katex-display')
  expect(renderMarkdown('\\[\n\\alpha(\\omega) = \\sum_n \\frac{f_n}{\\omega_n^2 - \\omega^2}\n\\]')).toContain(
    'katex-display',
  )
  expect(
    renderMarkdown('\\begin{align*}\na &= b + c \\\\\nd &= e + f\n\\end{align*}'),
  ).toContain('katex-display')
  expect(renderMarkdown('Inline display $$x^2 + y^2 = r^2$$ works')).toContain('katex-display')
  // Escaped dollar inside math does not prematurely terminate
  expect(renderMarkdown('$\\text{\\$} + x$')).toContain('katex')
  // Multiple display-math delimiters on one line split cleanly instead of erroring
  const twoOnOneLine = renderMarkdown('\\[x\\] and \\[y\\]')
  expect(twoOnOneLine).not.toContain('katex-error')
  expect(twoOnOneLine).toContain('and')
  expect((twoOnOneLine.match(/katex-display/g) ?? []).length).toBe(2)
})

test('syntax-highlights fenced code blocks while safely escaping HTML', () => {
  const rs = renderMarkdown('```rust\npub fn add(a: usize) -> usize { a + 1 }\n```')
  expect(rs).toContain('class="tok-kw"')
  expect(rs).toContain('class="tok-fn"')
  expect(rs).toContain('class="tok-type"')
  expect(rs).toContain('class="tok-num"')

  const py = renderMarkdown('```python\n# comment\ndef run(x):\n    return "<div>"\n```')
  expect(py).toContain('class="tok-cmt"')
  expect(py).toContain('class="tok-str"')
  expect(py).toContain('&lt;div&gt;')
  expect(py).not.toContain('<div>')
})

test('dollar amounts are not eaten as math', () => {
  const html = renderMarkdown('costs $5 and $10 total')
  expect(html).toContain('$5')
  expect(html).toContain('$10')
  expect(html).not.toContain('katex')
})

test('raw HTML in markdown is not passed through', () => {
  const html = renderMarkdown('<img src=x onerror=alert(1)> hi')
  expect(html).not.toContain('<img src=x')
  expect(html).toContain('&lt;img')
})

test('invalid TeX degrades instead of throwing', () => {
  expect(() => renderMarkdown('$\\frobnicate{$')).not.toThrow()
})

test('KaTeX size is bounded: a huge \\rule renders no dimension above 500em', () => {
  const html = renderMarkdown('$\\rule{100000em}{100000em}$')
  // The source TeX still echoes verbatim inside the MathML <annotation> (which
  // the sanitizer drops); what must be bounded is every rendered dimension.
  expect(html).not.toMatch(/[\w-]+\s*[:=]\s*"?100000em/)
  expect(html).toContain('height:500em;')
})

test('KaTeX macro expansion is bounded and does not throw', () => {
  expect(() => renderMarkdown('$\\def\\a{\\a\\a}\\a$')).not.toThrow()
})
