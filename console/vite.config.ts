/// <reference types="vitest/config" />
import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'

/**
 * The console's own version, baked into the bundle.
 *
 * The console ships inside `cryohub` — `/api/whoami`'s `hub_version` is this
 * same number by construction — so the crate manifest is the source of truth
 * rather than a second number in `package.json` that nothing keeps in step.
 * A build that cannot see it reports `''`, which every reader treats as
 * "unknown" and says nothing about.
 */
function consoleVersion(): string {
  try {
    const manifest = readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8')
    return /^\s*version\s*=\s*"([^"]+)"/m.exec(manifest)?.[1] ?? ''
  } catch {
    return ''
  }
}

/**
 * KaTeX's CSS lists every face as woff2 → woff → ttf. Every browser the
 * console supports takes the woff2, so the other two formats are 40 files
 * (~1.2 MB) that ship inside the cryohub binary for nothing. Dropping them
 * leaves dangling fallback URLs in the CSS that only a woff2-less browser
 * would ever request.
 */
function katexWoff2Only() {
  return {
    name: 'katex-woff2-only',
    generateBundle(_: unknown, bundle: Record<string, unknown>) {
      for (const name of Object.keys(bundle)) {
        if (/KaTeX_.*\.(ttf|woff)$/.test(name)) delete bundle[name]
      }
    },
  }
}

/**
 * Emits `precache.json` next to the build: the list of every file the service
 * worker should cache at install, plus a hash that names the cache. Hashed
 * assets already carry their content in their name, so hashing the sorted
 * filenames is enough to change the cache name whenever any asset changes.
 * `sw.js` and the manifest itself are excluded: the worker must always be
 * fetched fresh, and the manifest is what the worker fetches to learn the list.
 */
function precacheManifest(): Plugin {
  let outDir = 'dist'
  let latestHash = ''
  return {
    name: 'precache-manifest',
    apply: 'build',
    configResolved(cfg) {
      outDir = path.resolve(cfg.root, cfg.build.outDir)
    },
    generateBundle(_options, bundle) {
      const files = Object.keys(bundle)
        .filter((f) => f !== 'sw.js' && f !== 'precache.json')
        .map((f) => '/' + f)
      for (const always of ['/index.html', '/manifest.webmanifest', '/pcm-worklet.js']) {
        if (!files.includes(always)) files.push(always)
      }
      files.sort()
      latestHash = createHash('sha256').update(files.join('\n')).digest('hex').slice(0, 8)
      this.emitFile({
        type: 'asset',
        fileName: 'precache.json',
        source: JSON.stringify({ hash: latestHash, files }),
      })
    },
    closeBundle() {
      // Service-worker updates only trigger in browsers when `sw.js` itself
      // changes by at least 1 byte; stamping the precache hash into `dist/sw.js`
      // ensures every frontend deploy surfaces "Update available · Reload".
      if (!latestHash) return
      const swPath = path.join(outDir, 'sw.js')
      try {
        const raw = readFileSync(swPath, 'utf8')
        const stamped = `${raw.replace(/\n?\/\/ cryohub-console-build: [^\n]*\n?$/, '')}\n// cryohub-console-build: ${latestHash}\n`
        writeFileSync(swPath, stamped, 'utf8')
      } catch {
        /* sw.js absent in custom non-PWA builds */
      }
    },
  }
}

export default defineConfig({
  plugins: [react(), katexWoff2Only(), precacheManifest()],
  define: { 'import.meta.env.VITE_CONSOLE_VERSION': JSON.stringify(consoleVersion()) },
  // Single source of truth for the version shown in Settings.
  server: {
    // Pinned, not merely preferred: the native shell's `devUrl` in
    // `app/src-tauri/tauri.conf.json` hardcodes 5173, so Vite silently sliding
    // to 5174 when the port is taken would open the app window on a dead URL.
    // Fail loudly instead.
    port: 5173,
    strictPort: true,
    proxy: {
      // A local `cryohub start` listens here. Same-origin in dev, exactly as
      // Caddy makes it in production — and no path rewrite, because the hub
      // owns /api itself.
      '/api': { target: 'http://127.0.0.1:8765', changeOrigin: false, ws: true },
    },
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: './src/test/setup.ts',
    exclude: ['e2e/**', 'node_modules/**'],
  },
})
