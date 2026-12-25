/**
 * tsdown build: node half (lib/index.js, ESM) + browser client bundle
 * (lib/client.js, CJS closure-factory for window.__ModuleLoader__).
 * Mirrors the essentials of the DSH monorepo preset
 * (packages/client/tsdown.client.ts) without depending on the checkout.
 */
import { readFile } from 'node:fs/promises'
import { basename, dirname, relative, resolve as resolvePath, sep } from 'node:path'
import { defineConfig } from 'tsdown'
import { transform } from 'lightningcss'

/**
 * CSS Modules inline plugin (mirrors the DSH monorepo preset's
 * dsh-css-modules-inline): importing `x.module.css` yields the hashed class
 * map and auto-injects one <style data-plugin> tag at factory execution.
 * Plain `.css` imports (the shared token/class sheet) inject the same way
 * without a class map.
 */
const CSS_VIRTUAL_PREFIX = '\0dsh-css:'
const CSS_VIRTUAL_SUFFIX = '.mjs'
const PLUGIN_ID = 'dsh-oh-my-ticket'

function cssModulesPlugin() {
  // Virtual ids appear in bundle comments and determine CSS module hashes.
  // Keep the checkout path solely for filesystem access.
  const root = process.cwd()
  return {
    name: 'dsh-css-modules-inline',
    resolveId(source: string, importer: string | undefined) {
      if (!source.endsWith('.css')) return null
      const abs = importer !== undefined ? resolvePath(dirname(importer), source) : source
      return CSS_VIRTUAL_PREFIX + relative(root, abs).split(sep).join('/') + CSS_VIRTUAL_SUFFIX
    },
    async load(virtualId: string) {
      if (!virtualId.startsWith(CSS_VIRTUAL_PREFIX)) return null
      const fileId = virtualId.slice(CSS_VIRTUAL_PREFIX.length, -CSS_VIRTUAL_SUFFIX.length)
      const path = resolvePath(root, fileId)
      this.addWatchFile(path)
      const source = await readFile(path)
      const isModule = fileId.endsWith('.module.css')
      const { code, exports: cssExports } = transform({
        filename: fileId,
        code: source,
        cssModules: isModule ? { pattern: '[hash]_[local]' } : undefined,
        minify: true,
      })
      // Lightning CSS does not guarantee export order across processes.
      const classMap: Record<string, string> = {}
      for (const [local, exp] of Object.entries(cssExports ?? {})) classMap[local] = exp.name
      return [
        `const css = ${JSON.stringify(code.toString())};`,
        `const tagId = ${JSON.stringify(`${PLUGIN_ID}/${basename(fileId)}`)};`,
        'if (typeof document !== \'undefined\' && document.querySelector(\'style[data-plugin-css=\' + JSON.stringify(tagId) + \']\') === null) {',
        '  const tag = document.createElement(\'style\');',
        `  tag.dataset.plugin = ${JSON.stringify(PLUGIN_ID)};`,
        '  tag.dataset.pluginCss = tagId;',
        '  tag.textContent = css;',
        '  document.head.appendChild(tag);',
        '}',
        `export default ${JSON.stringify(classMap, Object.keys(classMap).sort())};`,
      ].join('\n')
    },
  }
}

/**
 * Externals answered by the browser loader module table at runtime
 * (packages/client/web/src/platform.ts PLATFORM_MODULES). Everything else
 * must inline — a require() the table cannot answer throws at boot.
 */
const CLIENT_EXTERNALS: readonly string[] = [
  'react',
  'react/jsx-runtime',
  'react-dom',
  'react-dom/client',
  '@deepseek-ai/cordis',
  '@deepseek-ai/dsh-client-ui-slots',
  '@deepseek-ai/dsh-client-ui-primitives',
  '@deepseek-ai/dsh-client-ui-attachment',
  '@deepseek-ai/dsh-client-schema-form',
  // Static platform-table row (packages/client/web/src/platform.ts
  // PLATFORM_MODULES): keep the snapshot store external so every plugin
  // observes the shell's singleton instance.
  '@deepseek-ai/dsh-client-store',
]

const NODE_ENV = process.env.NODE_ENV ?? 'production'

export default defineConfig([
  {
    name: 'dsh-oh-my-ticket',
    entry: ['src/index.ts'],
    outDir: 'lib',
    format: ['esm'],
    platform: 'node',
    target: 'es2024',
    fixedExtension: false,
    dts: false,
    clean: false,
    // Self-contained artifact: defineTool (dsh-tools) and schemastery are pure
    // builder/validation libraries with no cross-plugin runtime identity, so
    // inlining them lets the installed package run without resolving any
    // @deepseek-ai/* dependency from the profile.
    external: [],
  },
  {
    name: 'oh-my-ticket/client',
    entry: { client: 'src/client/index.ts' },
    outDir: 'lib',
    format: 'cjs',
    platform: 'browser',
    dts: false,
    sourcemap: true,
    clean: false,
    external: [...CLIENT_EXTERNALS],
    noExternal: (id: string) => (CLIENT_EXTERNALS.includes(id) ? undefined : true),
    plugins: [cssModulesPlugin()],
    define: {
      'process.env.NODE_ENV': JSON.stringify(NODE_ENV),
      'import.meta.env.MODE': JSON.stringify(NODE_ENV),
      'import.meta.env': JSON.stringify({ MODE: NODE_ENV }),
    },
    outputOptions: {
      entryFileNames: 'client.js',
      banner: `window.__ModuleLoader__.load({ id: "dsh-oh-my-ticket", factory: (require) => {`,
      footer: 'return module.exports; } });',
      intro: 'var module = { exports: {} }; var exports = module.exports;',
    },
  },
])
