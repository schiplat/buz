import { readdirSync, readFileSync, statSync } from 'node:fs'
import { extname, join, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

/**
 * Type-scale gate.
 *
 * Font size is a role with exactly one value, like spacing and surfaces. The
 * sizes below are the only ones the dashboard may render, so a new
 * `text-[13px]` fails `npm test` (and CI) instead of shipping as the next
 * "this page's text is smaller than that page's" regression.
 *
 *   11px  text-[11px]  uppercase labels, chips, table headers, summary text
 *   12px  text-xs      secondary text, hints, mono values, compact controls
 *   14px  text-sm      body, form controls, table cells, nav items, field labels
 *   16px  text-base    card / section heading, dialog title
 *   18px  text-lg      stat numbers
 *   20px  text-xl      page title
 *   24px  text-2xl     reserved, not used by app chrome
 *
 * Changing the scale is a design decision, not a page fix: change it here
 * together with the role utilities in src/style.css, then sweep whatever this
 * test lists.
 *
 * The only way around it is a line permit — `<!-- type-scale:ok why -->` on the
 * same line — for drawings that happen to be glyphs (an emoji, the 404 numeral).
 * Permits are an exact, listed set: adding one means editing that list on purpose.
 */
const SCALE_PX = [11, 12, 14, 16, 18, 20, 24]
const NAMED_STEPS: ReadonlyArray<readonly [string, number]> = [
  ['xs', 12],
  ['sm', 14],
  ['base', 16],
  ['lg', 18],
  ['xl', 20],
  ['2xl', 24],
]
const STEP_BY_PX = new Map(NAMED_STEPS.map(([name, px]) => [px, `text-${name}`]))
const DISPLAY_SIZE = /^[3-9]xl$/
const LABEL_PX = 11

// vitest exposes `import.meta.url` as a plain absolute path; Vite and Node as a file: URL.
const HERE = import.meta.url.startsWith('file:') ? fileURLToPath(import.meta.url) : import.meta.url
const SRC = join(HERE, '..', '..')
const EXTENSIONS = new Set(['.vue', '.ts', '.css'])

interface Hit {
  line: number
  token: string
  why: string
}

function sourceFiles(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === '__tests__') continue
    const full = join(dir, entry)
    if (statSync(full).isDirectory()) sourceFiles(full, out)
    else if (EXTENSIONS.has(extname(full))) out.push(full)
  }
  return out
}

function lineOf(text: string, index: number): number {
  let line = 1
  for (let i = 0; i < index; i++) if (text.charCodeAt(i) === 10) line++
  return line
}

/** A length in px; NaN for the display sizes; undefined when it is not a size at all. */
function toPx(value: string): number | undefined {
  const match = /^(\d*\.?\d+)(px|rem|em)?$/.exec(value.trim())
  if (!match) return undefined
  const amount = Number(match[1])
  return match[2] && match[2] !== 'px' ? amount * 16 : amount
}

/** Font size carried by a `text-…` utility, in the units of `toPx`. */
function sizeOf(raw: string): number | undefined {
  if (raw.startsWith('[')) return toPx(raw.slice(1, -1).replace(/^length:/, ''))
  if (DISPLAY_SIZE.test(raw)) return Number.NaN
  return NAMED_STEPS.find(([name]) => name === raw)?.[1]
}

function offScale(px: number, bracket: boolean): string | undefined {
  const scale = SCALE_PX.join(' / ')
  if (Number.isNaN(px)) return `display sizes are not part of the type scale (${scale}px)`
  if (!SCALE_PX.includes(px)) {
    return `off the type scale (${scale}px, nothing below ${LABEL_PX}px) — pick the role's size`
  }
  // 11px is the only size without a named step, so it is the one legitimate bracket size.
  if (bracket && STEP_BY_PX.has(px)) return `${px}px has one spelling: ${STEP_BY_PX.get(px)}`
  return undefined
}

const UTILITY = /(?<![\w-])text-(\[[^\]\n]*\]|[a-z0-9]+)(?![\w-])/g
const QUOTED = /"[^"\n]*"|'[^'\n]*'/g
const UPPERCASE = /(?<![\w-])uppercase(?![\w-])/
/** Line-level permit for drawings that happen to be glyphs (an emoji, the 404 numeral), not text. */
const PERMIT = /type-scale:ok/

function lineWith(text: string, index: number): string {
  const start = text.lastIndexOf('\n', index - 1) + 1
  return text.slice(start, text.indexOf('\n', index) === -1 ? undefined : text.indexOf('\n', index))
}

function permitted(text: string, index: number): boolean {
  return PERMIT.test(lineWith(text, index))
}

function utilityHits(text: string): Hit[] {
  const hits: Hit[] = []
  for (const match of text.matchAll(UTILITY)) {
    if (permitted(text, match.index)) continue
    const px = sizeOf(match[1])
    if (px === undefined) continue
    const why = offScale(px, match[1].startsWith('['))
    if (why) hits.push({ line: lineOf(text, match.index), token: match[0], why })
  }
  return hits
}

/** `style="font-size: …"` and editor / terminal / chart options. */
function inlineHits(text: string): Hit[] {
  const hits: Hit[] = []
  for (const match of text.matchAll(/font-?[sS]ize:\s*['"]?([^,;'"})\n]+)/g)) {
    if (permitted(text, match.index)) continue
    const px = toPx(match[1])
    const why = px === undefined ? undefined : offScale(px, false)
    if (why) hits.push({ line: lineOf(text, match.index), token: match[0].trim(), why })
  }
  return hits
}

/** Uppercase text is the label role, so it is always the 11px step. */
function labelHits(text: string): Hit[] {
  const hits: Hit[] = []
  for (const string of text.matchAll(QUOTED)) {
    if (!UPPERCASE.test(string[0])) continue
    for (const match of string[0].matchAll(UTILITY)) {
      const at = (string.index ?? 0) + (match.index ?? 0)
      if (permitted(text, at)) continue
      const px = sizeOf(match[1])
      if (px === undefined || px === LABEL_PX) continue
      hits.push({
        line: lineOf(text, at),
        token: match[0],
        why: `uppercase text is the label role — ${LABEL_PX}px (text-[${LABEL_PX}px]), nothing else`,
      })
    }
  }
  return hits
}

interface Rule {
  name: string
  scan: (text: string) => Hit[]
  bad: string[]
  good: string[]
}

const rules: readonly Rule[] = [
  {
    name: 'utility font sizes are on the scale and spelled one way',
    scan: utilityHits,
    bad: [
      'class="text-[10.5px] text-muted-foreground"',
      'class="font-mono text-[13px]"',
      'class="text-[12px]"',
      'class="mt-2 text-3xl font-bold"',
      'class="text-[0.625rem]"',
    ],
    good: [
      'class="text-[11px] uppercase"',
      'class="text-sm text-muted-foreground"',
      'class="text-[#ff0000]"',
      'class="text-left text-muted-foreground/60"',
      '<p class="text-6xl">404</p><!-- type-scale:ok display numeral -->',
    ],
  },
  {
    name: 'inline and script font sizes are on the scale',
    scan: inlineHits,
    bad: ['style="font-size: 9px"', "fontSize: '13px'", 'fontSize: 10.5,'],
    good: ['fontSize: 12,', 'font-size: 11px;', 'fontSize: TERM_FONT_SIZE,'],
  },
  {
    name: 'uppercase labels use the 11px step',
    scan: labelHits,
    bad: [
      `:class="cond ? 'text-xs uppercase' : ''"`,
      'class="text-[9px] font-semibold uppercase"',
      'class="uppercase text-sm"',
    ],
    good: ['class="text-[11px] font-semibold uppercase"', 'class="font-mono text-[13px]"'],
  },
]

describe('type scale', () => {
  const sources = sourceFiles(SRC).map((file) => ({
    file,
    text: readFileSync(file, 'utf8'),
  }))

  it('really scans the dashboard sources', () => {
    expect(sources.some(({ file }) => file.endsWith('/style.css'))).toBe(true)
    expect(sources.length).toBeGreaterThan(100)
  })

  // A gate that cannot fail guards nothing: each rule must catch a known-bad sample.
  it.each(rules)('$name — detects a violation', ({ scan, bad, good }) => {
    for (const sample of bad) expect(scan(sample).length, `should flag: ${sample}`).toBeGreaterThan(0)
    for (const sample of good) expect(scan(sample), `should allow: ${sample}`).toEqual([])
  })

  it.each(rules)('$name', ({ scan }) => {
    const violations = sources.flatMap(({ file, text }) =>
      scan(text).map((hit) => `${relative(process.cwd(), file)}:${hit.line}  ${hit.token} — ${hit.why}`),
    )
    expect(
      violations,
      `\nType-scale violations (${violations.length}). The scale is ${SCALE_PX.join(' / ')}px; ` +
        'resize by role, do not add a step.\n' +
        violations.join('\n'),
    ).toEqual([])
  })

  it('line permits are an exact, listed set', () => {
    const permitted = sources.flatMap(({ file, text }) =>
      text
        .split('\n')
        .filter((line) => PERMIT.test(line))
        .map((line) => `${relative(process.cwd(), file)}: ${(line.match(UTILITY) ?? ['?'])[0]}`),
    )
    expect(permitted).toEqual([
      'src/components/ErrorBoundary.vue: text-3xl',
      'src/pages/NotFound.vue: text-6xl',
    ])
  })
})
