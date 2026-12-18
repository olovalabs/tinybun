import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const cliOnly = process.argv.includes('--cli-only');
const binary = process.argv[2] && process.argv[2] !== '--cli-only'
  ? resolve(process.argv[2])
  : fileURLToPath(new URL(`../target/release/tb${process.platform === 'win32' ? '.exe' : ''}`, import.meta.url));
const root = mkdtempSync(join(tmpdir(), 'tb install '));
const env = { ...process.env, TB_CACHE_DIR: join(root, 'cache') };
if (cliOnly) {
  delete env.TB_JSC_LIBRARY;
  env.HOME = env.USERPROFILE = root;
}
function tb(cwd, ...args) {
  return execFileSync(binary, args, { cwd, env, encoding: 'utf8' });
}
function check(cwd, code) {
  execFileSync(process.execPath, ['-e', code], { cwd, env });
}

try {
  const project = join(root, 'project');
  const app = join(project, 'packages', 'app');
  const lib = join(project, 'packages', 'lib');
  mkdirSync(app, { recursive: true });
  mkdirSync(lib);
  writeFileSync(join(project, 'package.json'), JSON.stringify({ name: 'root', private: true, workspaces: ['packages/*'] }));
  writeFileSync(join(app, 'package.json'), JSON.stringify({ name: 'app', dependencies: { '@tb/lib': '^1' } }));
  writeFileSync(join(lib, 'package.json'), JSON.stringify({ name: '@tb/lib', version: '1.0.0', main: 'index.js' }));
  writeFileSync(join(lib, 'index.js'), 'module.exports = 42;');
  tb(project, 'i', 'zod@4.6.7', '--backend', 'linked');
  const installed = join(project, 'node_modules', 'zod');
  const cached = realpathSync(installed);
  assert.ok(cached.startsWith(realpathSync(env.TB_CACHE_DIR)));
  check(app, 'require("zod").literal(42).parse(require("@tb/lib"))');
  const lock = readFileSync(join(project, 'tb.lock'));
  tb(project, 'i', '--frozen', '--backend', 'hardlink');
  assert.notEqual(realpathSync(installed), cached);
  assert.ok(statSync(join(installed, 'index.js')).nlink >= 2);
  tb(project, 'i', '--frozen', '--backend', 'copyfile');
  assert.equal(statSync(join(installed, 'index.js')).nlink, 1);
  assert.deepEqual(readFileSync(join(project, 'tb.lock')), lock);
  check(project, 'require("zod").literal(42).parse(42)');
  tb(project, 'i', 'is-odd@3.0.1', '-w', 'app', '--backend', 'linked');
  check(app, 'if (!require("is-odd")(3)) process.exit(1)');
  tb(project, 'add', 'semver@7.7.2', '--backend', 'linked');
  assert.equal(tb(project, 'exec', 'semver', '--', '1.2.3').trim(), '1.2.3');
  tb(project, 'remove', 'zod', '--backend', 'linked');
  assert.equal(JSON.parse(readFileSync(join(cached, 'package.json'))).version, '4.6.7');
  tb(project, 'i', 'zod@4.6.7', '--backend', 'linked');
  assert.equal(realpathSync(installed), cached);
  check(app, 'require("zod").literal(42).parse(require("@tb/lib"))');
  console.log('Passed linked, hardlink, copy, workspace, nested dependency, bin, removal, and cache reuse checks');
  assert.equal(tb(project, 'x', '--no-install', 'semver', '1.2.3').trim(), '1.2.3');
  assert.equal(tb(project, 'x', '-p', 'semver@7.7.2', 'semver', '2.3.4').trim(), '2.3.4');
  assert.match(tb(project, 'pm', 'ls', '--all'), /is-odd@3\.0\.1/);
  tb(project, 'add', '-D', 'picocolors@1.1.1', 'kleur@4.1.5');
  const pkg = () => JSON.parse(readFileSync(join(project, 'package.json')));
  assert.deepEqual(pkg().devDependencies, { picocolors: '1.1.1', kleur: '4.1.5' });
  tb(project, 'rm', 'picocolors', 'kleur');
  assert.deepEqual(pkg().devDependencies, {});
  tb(project, 'ci');
  assert.match(tb(project, 'why', 'is-number'), /is-odd/);
  rmSync(installed, { recursive: true, force: true });
  tb(project, 'i', '--offline', '--frozen');
  check(project, 'require("zod").literal(42).parse(42)');
  assert.throws(() => tb(project, 'add', '--offline', 'tb-not-in-cache'));
  assert.ok(!pkg().dependencies['tb-not-in-cache']);
  const scripts = { predev: 'node event.cjs', dev: 'node event.cjs', postdev: 'node event.cjs' };
  writeFileSync(join(app, 'event.cjs'), 'console.log([process.env.npm_lifecycle_event, ...process.argv.slice(2)].join(\":\"))');
  writeFileSync(join(app, 'package.json'), JSON.stringify({ name: 'app', scripts }));
  assert.match(tb(app, 'run'), /dev: node event.cjs/);
  const events = tb(project, 'dev', '-w', 'app', '--port', '4300').trim().split(/\r?\n/);
  assert.deepEqual(events, ['predev', 'dev:--port:4300', 'postdev']);
  assert.match(tb(project, 'run', '--filter', 'a*', 'dev', '--', 'one argument'), /dev:one argument/);
  assert.match(tb(project, 'run', 'dev', '--workspaces', '--if-present'), /postdev/);
  assert.match(tb(project, '--cwd', 'packages/app', 'dev'), /postdev/);
  writeFileSync(join(lib, 'package.json'), JSON.stringify({
    name: '@tb/lib', version: '1.0.0', scripts: { dev: 'node -e "console.log(123)"' }
  }));
  const parallel = tb(project, 'run', '--parallel', 'dev');
  assert.match(parallel, /123/);
  assert.match(parallel, /postdev/);
  assert.match(tb(project, 'run', '--sequential', 'dev'), /123[\s\S]*predev/);
  const before = readFileSync(join(project, 'package.json'));
  const create = () => tb(project, 'create', 'vite@9.4.1', 'web', '--', '--template', 'vanilla-ts', '--no-interactive');
  if (cliOnly) {
    // Node is on PATH for the harness. An ESM package must not silently use it.
    assert.throws(create, /ES modules require the TinyBun JSC library/);
    console.log('Passed missing-runtime check without falling back to Node');
  } else {
    create();
    const web = JSON.parse(readFileSync(join(project, 'web', 'package.json')));
    assert.equal(web.name, 'web');
    assert.ok(web.devDependencies.typescript && web.devDependencies.vite);
    console.log('Passed Vite scaffolding check');
  }
  assert.deepEqual(readFileSync(join(project, 'package.json')), before);
  console.log('Passed package runner, multi-add/remove, scripts and filtering checks');

  const hooks = join(root, 'hooks');
  mkdirSync(join(hooks, 'node_modules', 'hook-test'), { recursive: true });
  writeFileSync(join(hooks, 'package.json'), JSON.stringify({ name: 'hooks' }));
  const hook = join(hooks, 'node_modules', 'hook-test');
  writeFileSync(join(hook, 'package.json'), JSON.stringify({
    name: 'hook-test', version: '1.0.0',
    scripts: { install: 'node hook.cjs', postinstall: 'node hook.cjs' },
  }));
  writeFileSync(join(hook, 'hook.cjs'), `require('node:fs').appendFileSync('events', process.env.npm_lifecycle_event + ' ')`);
  assert.match(tb(hooks, 'pm', 'untrusted'), /hook-test/);
  tb(hooks, 'pm', 'trust', 'hook-test');
  assert.equal(readFileSync(join(hook, 'events'), 'utf8'), 'install postinstall ');
  assert.doesNotMatch(tb(hooks, 'pm', 'untrusted'), /hook-test/);
  tb(hooks, 'i');
  assert.equal(readFileSync(join(hook, 'events'), 'utf8'), 'install postinstall ');
  tb(project, 'pm', 'cache', 'rm');
  assert.throws(() => tb(project, 'info', '--offline', 'zod'));
  console.log('Passed offline cache, workspace scheduling, why, and trusted lifecycle checks');
} finally {
  rmSync(root, { recursive: true, force: true });
}
