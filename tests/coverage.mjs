// How many lines of src/ the tests run: `node tests/coverage.mjs`.
//
// The tests start apps that `lynrs` builds, so these programs are measured too: their profiles come from the environment.
// Needs rustc's own tools (`rustup component add llvm-tools`). Unit tests (`#[cfg(test)] mod tests`, tests.rs, temp.rs) aren't counted as code.
//
//   --report        only the report of the last run
//   -- --include-ignored  also the tests that are left out of `cargo test` (a release build)
//   --lines <file>  the lines of a file that no test runs
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';

// Percent of lines that must be run: a little under what was measured. `parts` are files or folders of src/.
const MINIMUM = {
  all: 86.5,
  parts: {
    // Studio, the Admin Console and the UI kit; the project's settings and layout
    'admin dev ui': 98.5,
    'compiler/project.rs native/settings.rs native/graph.rs cli/scaffold.rs': 98.5,
    // The language server, and the checks and builds it runs
    'lsp/mod.rs': 95,
    'native/run.rs': 95,
  },
};

const root = resolve(import.meta.dirname, '..');
const target = join(root, 'target', 'coverage');
const profiles = join(target, 'profiles');
const args = process.argv.slice(2);
const run = (cmd, list, options = {}) => {
  const done = spawnSync(cmd, list, { cwd: root, encoding: 'utf8', maxBuffer: 1 << 30, ...options });
  if (done.error) throw done.error;
  return done;
};
const sysroot = run('rustc', ['--print', 'sysroot']).stdout.trim();
const host = /host: (\S+)/.exec(run('rustc', ['-vV']).stdout)[1];
const tool = name => join(sysroot, 'lib', 'rustlib', host, 'bin', name);
if (!existsSync(tool('llvm-cov'))) {
  console.error('llvm-cov is missing: rustup component add llvm-tools');
  process.exit(1);
}

if (!args.some(a => ['--report', '--lines', '--all-lines'].includes(a))) {
  rmSync(profiles, { recursive: true, force: true });
  mkdirSync(profiles, { recursive: true });
  const env = { ...process.env, CARGO_TARGET_DIR: target, RUSTFLAGS: '-C instrument-coverage', LLVM_PROFILE_FILE: join(profiles, '%8m.profraw') };
  const tests = run('cargo', ['test', '--locked', '--no-fail-fast', ...args], { env, stdio: 'inherit' });
  if (tests.status !== 0) process.exit(tests.status ?? 1);
}

const report = join(target, 'lcov.info');
if (!args.includes('--lines') && !args.includes('--all-lines')) writeFileSync(report, measure());

// Every program that was measured: the tests, lynrs, and the apps in target/coverage/tmp. (Cargo has them in deps/, and
// since 1.100 in build/<package>/<hash>/out/)
function measure() {
  const programs = [];
  const look = dir => {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, e.name);
      if (e.isDirectory()) {
        if (!['incremental', 'profiles', '.fingerprint'].includes(e.name)) look(path);
      } else if (e.isFile() && !/\.|^build[-_]script/.test(e.name) && statSync(path).mode & 0o111 && /\/(deps|debug|release|out)$/.test(dir)) programs.push(path);
    }
  };
  look(target);
  const done = (name, list) => {
    const r = run(tool(name), list);
    if (r.status === 0) return r.stdout;
    console.error(r.stderr);
    process.exit(1);
  };
  const profile = join(target, 'all.profdata');
  const list = join(target, 'profiles.txt');
  writeFileSync(list, readdirSync(profiles).filter(f => f.endsWith('.profraw')).map(f => join(profiles, f)).join('\n'));
  // (a program that was stopped leaves half a profile)
  done('llvm-profdata', ['merge', '-sparse', '--failure-mode=all', '-f', list, '-o', profile]);
  const [first, ...others] = programs;
  return done('llvm-cov', ['export', '-format=lcov', `-instr-profile=${profile}`, first, ...others.flatMap(p => ['-object', p])]);
}

const files = new Map();
let lines;
for (const line of readFileSync(report, 'utf8').split('\n')) {
  if (line.startsWith('SF:')) {
    const name = relative(join(root, 'src'), line.slice(3));
    lines = name.startsWith('..') || name.endsWith('/tests.rs') || name === 'temp.rs' ? undefined : files.get(name) ?? files.set(name, new Map()).get(name);
  } else if (lines && line.startsWith('DA:')) {
    const [n, count] = line.slice(3).split(',').map(Number);
    lines.set(n, Math.max(lines.get(n) ?? 0, count));
  }
}
const all = args.indexOf('--all-lines');
if (all >= 0) {
  for (const [n, count] of [...files.get(args[all + 1]) ?? []].sort((a, b) => a[0] - b[0])) console.log(n, count);
  process.exit(0);
}
const rows = [];
for (const [name, counted] of [...files].sort()) {
  const text = readFileSync(join(root, 'src', name), 'utf8').split('\n');
  const tests = text.findIndex((l, i) => /^#\[cfg\((test|all\(test, .*\))\)\]$/.test(l) && /^(pub\(crate\) )?mod \w+ \{/.test(text[i + 1] ?? ''));
  const code = [...counted].filter(([n]) => tests < 0 || n <= tests).sort((a, b) => a[0] - b[0]);
  rows.push({ name, text, all: code.length, run: code.filter(([, c]) => c > 0).length, not: code.filter(([, c]) => c === 0).map(([n]) => n) });
}
const at = args.indexOf('--lines');
if (at >= 0) {
  const r = rows.find(r => r.name === args[at + 1]?.replace(/^src\//, ''));
  if (!r) throw new Error(`${args[at + 1]} isn't a measured file of src/`);
  for (const n of r.not) console.log(`${String(n).padStart(5)}  ${r.text[n - 1]}`);
  process.exit(0);
}
const percent = of => {
  const [all, done] = of.reduce(([a, d], r) => [a + r.all, d + r.run], [0, 0]);
  return { all, done, percent: all ? (100 * done) / all : 0 };
};
for (const r of rows) console.log(`${percent([r]).percent.toFixed(1).padStart(6)}%  ${String(r.run).padStart(5)} of ${String(r.all).padEnd(5)}  ${r.name}`);
let low = false;
const say = (what, of, minimum) => {
  const p = percent(of);
  const ok = p.percent >= minimum && p.all > 0;
  low ||= !ok;
  console.log(`${p.percent.toFixed(2)}%  ${p.done} of ${p.all}  ${what}${minimum ? ` (at least ${minimum}%)${ok ? '' : ' TOO LOW'}` : ''}`);
  // (in CI there is no other way to see which)
  if (!ok && what !== 'src/') for (const r of of) for (const n of r.not) console.log(`  ${r.name}:${n}  ${r.text[n - 1]}`);
};
console.log('');
for (const [part, minimum] of Object.entries(MINIMUM.parts)) say(part, rows.filter(r => part.split(' ').some(p => r.name === p || r.name.startsWith(p.replace(/\/?$/, '/')))), minimum);
say('src/', rows, MINIMUM.all);
process.exit(low ? 1 : 0);
