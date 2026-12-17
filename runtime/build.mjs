// Minifies the browser runtime into runtime/dist, embedded into Rust binaries via include_str!.
// End users never need Node.js; this script is only for developing runtime/*.js.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, watch, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const plainAt = process.argv.indexOf('--plain');
const plain = plainAt !== -1;
const dist = plain ? process.argv[plainAt + 1] : join(here, 'dist');
if (plain && !dist) throw new Error('--plain needs a directory');
const FILES = ['lyn', 'nav', 'hmr', 'blocks', 'components', 'context', 'live', 'call', 'server'];
const SERVED = new Set(['lyn', 'nav', 'hmr']);
const OPTIONS = { ecma: 2020, compress: { passes: 2 }, mangle: true, format: { comments: false } };

let minify = null;
if (!plain) {
  try {
    ({ minify } = await import('terser'));
  } catch {
    try {
      ({ minify } = await import('../../phpeir/node_modules/terser/dist/bundle.min.js'));
    } catch {
      throw new Error('terser is not installed: run `npm ci` in the repository root first');
    }
  }
}

const banner = (name) => `/*! Lyn-Rust runtime${name === 'lyn' ? '' : ': ' + name} | MIT | https://github.com/lynjsx/lyn-rust */\n`;

async function min(code, what) {
  if (plain) return code;
  try {
    return (await minify(code, OPTIONS)).code;
  } catch (err) {
    throw new Error(`${what}: ${err.message} (line ${err.line}, col ${err.col})`);
  }
}

function parseRustStdlib(source) {
  const params = /^\(\((\{[^}]*\})\) => \{$/m.exec(source);
  if (!params) throw new Error('rust.js: factory header not found');
  const helpers = {};
  const functions = {};
  let current = null;
  let kind = null;
  for (const line of source.split(/\r?\n/)) {
    let m;
    if ((m = /^  function ([A-Za-z_]\w*)\(/.exec(line))) {
      [kind, current] = ['helper', m[1]];
      helpers[current] = line;
      continue;
    }
    if (kind === 'helper') {
      helpers[current] += '\n' + line;
      if (line === '  }') [kind, current] = [null, null];
      continue;
    }
    if ((m = /^    ([A-Za-z_]\w*)(?:\(|,$|: )/.exec(line))) {
      [kind, current] = ['function', m[1]];
      functions[current] = line;
      continue;
    }
    if (kind === 'function') {
      if (line === '  };' || line.startsWith('    // ')) {
        [kind, current] = [null, null];
        continue;
      }
      functions[current] += '\n' + line;
    }
  }
  return { params: params[1], helpers, functions };
}

function needsOf(helpers, functions) {
  const needs = {};
  const all = { ...helpers, ...functions };
  for (const [name, code] of Object.entries(all)) {
    const deps = new Set();
    for (const m of code.matchAll(/\bphp\.([A-Za-z_]\w*)/g)) {
      if (m[1] !== name && m[1] in functions) deps.add(m[1]);
    }
    for (const helper of Object.keys(helpers)) {
      if (helper !== name && new RegExp('(?<![\\w$.])' + helper + '\\b').test(code)) deps.add(helper);
    }
    needs[name] = [...deps];
  }
  return needs;
}

async function buildRustJson(source) {
  const { params, helpers, functions } = parseRustStdlib(source);
  const out = { params: params.replace(/\s+/g, ''), helpers: {}, functions: {}, needs: needsOf(helpers, functions) };
  for (const [name, code] of Object.entries(helpers)) {
    out.helpers[name] = (await min(code, 'rust.js ' + name)).replace(/;$/, '');
  }
  for (const [name, code] of Object.entries(functions)) {
    if (plain) {
      out.functions[name] = code.replace(/,\s*$/, '');
      continue;
    }
    const wrapped = await min('var o = {\n' + code.replace(/,\s*$/, '') + '\n};', 'rust.js ' + name);
    const m = /^var o=\{([\s\S]*)\};?$/.exec(wrapped);
    if (!m) throw new Error(`rust.js ${name}: unexpected minified shape: ${wrapped.slice(0, 80)}`);
    out.functions[name] = m[1];
  }
  return out;
}

async function build() {
  mkdirSync(dist, { recursive: true });
  const manifest = { sources: {} };
  const report = [];
  for (const name of [...FILES, 'rust']) {
    const source = readFileSync(join(here, name + '.js'), 'utf8');
    manifest.sources[name + '.js'] = createHash('sha256').update(source).digest('hex');
    if (name === 'rust') {
      writeFileSync(join(dist, 'rust.json'), JSON.stringify(await buildRustJson(source), null, 1) + '\n');
      continue;
    }
    const code = (SERVED.has(name) ? banner(name) : '') + (plain ? source : (await min(source, name + '.js')) + '\n');
    writeFileSync(join(dist, name + '.js'), code);
    report.push(`${name}.js ${source.length} -> ${code.length} bytes`);
  }
  writeFileSync(join(dist, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  console.log(report.join('\n') + '\nrust.json written');
}

await build();

if (process.argv.includes('--watch') && !plain) {
  console.log('Watching runtime/*.js');
  let timer = null;
  watch(here, (event, file) => {
    if (!file || !/^(lyn|nav|hmr|blocks|components|context|live|call|server|rust)\.js$/.test(file)) return;
    clearTimeout(timer);
    timer = setTimeout(() => build().catch((err) => console.error(err.message)), 50);
  });
}
