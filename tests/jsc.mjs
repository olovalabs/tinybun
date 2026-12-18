import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const tb = resolve(process.argv[2] ?? 'target/release/tb');
const dir = mkdtempSync(join(tmpdir(), 'tb jsc '));
function run(code, ...args) {
  writeFileSync(join(dir, 'test.js'), code);
  const result = spawnSync(tb, ['test.js', ...args], {
    cwd: dir, encoding: 'utf8', timeout: 5000,
    env: { ...process.env, TB_JSC: join(dir, 'no-shell') },
  });
  assert.ifError(result.error);
  assert.equal(result.signal, null, result.stderr);
  return result;
}
try {
  const arg = '雪 "quoted" \\ paths';
  const result = run(`console.log(process.pid, arguments[0]);
    console.error(process.argv[2]);
    Promise.resolve(6 * 7).then(print);`, arg);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, `${result.pid} ${arg}\n42\n`);
  assert.equal(result.stderr, `${arg}\n`);
  for (const [source, message] of [['throw new Error("oops")', /Error: oops/], ['const =', /SyntaxError/]]) {
    const result = run(source);
    assert.equal(result.status, 1);
    assert.match(result.stderr, message);
  }
  console.log('Passed in-process JSC execution, arguments, promises, exceptions and VM teardown');
  const printed = spawnSync(tb, ['-p', '21 * 2 // trailing comment'], {cwd:dir, encoding:'utf8', env:{...process.env, PATH:dir}});
  assert.equal(printed.status, 0, printed.stderr);
  assert.equal(printed.stdout, '42\n');
  const wasm = run(`
    const memory = new WebAssembly.Memory({initial:1});
    const bytes = Buffer.from(memory.buffer, 4, 4);
    bytes.write('A雪', 'utf16le');
    WebAssembly.compile(Uint8Array.of(0,97,115,109,1,0,0,0))
      .then(WebAssembly.instantiate)
      .then(() => console.log(Buffer.from(memory.buffer, 2, 8).toString('hex')));
  `);
  assert.equal(wasm.status, 0, wasm.stderr);
  assert.equal(wasm.stdout.trim(), '00004100ea960000');
  const modules = join(dir, 'node_modules', 'example');
  mkdirSync(modules, {recursive:true});
  writeFileSync(join(modules, 'package.json'), JSON.stringify({name:'example', type:'module', exports:{'.':{import:'./main.js', require:'./main.cjs'}}}));
  writeFileSync(join(modules, 'main.js'), 'export const answer = 42;');
  writeFileSync(join(modules, 'main.cjs'), 'module.exports = {answer: 21};');
  writeFileSync(join(dir, 'two words.mjs'), 'export default await Promise.resolve("loaded");');
  writeFileSync(join(dir, 'package.json'), JSON.stringify({name:'app', type:'module', imports:{'#dep':'./two words.mjs'}}));
  writeFileSync(join(dir, 'entry.js'), `
    import {createRequire} from 'node:module';
    import {answer} from 'example';
    import {fileURLToPath} from 'node:url';
    import fs from 'node:fs';
    import {hash} from 'node:crypto';
    import text from '#dep';
    const require = createRequire(import.meta.url);
    console.log(text, answer, require('example').answer);
    console.log(fileURLToPath(import.meta.url) === import.meta.filename, fs.existsSync(import.meta.filename));
    console.log(hash('sha256','abc','hex').slice(0,8));
    console.log((await import('./two words.mjs')).default);
    setTimeout(() => { throw Error('unreferenced timer blocked shutdown') }, 10000).unref();
  `);
  const esm = spawnSync(tb, ['entry.js'], {cwd:dir, encoding:'utf8', timeout:5000, env:{...process.env, PATH:dir, TB_JSC:join(dir,'no-shell')}});
  assert.equal(esm.status, 0, esm.stderr);
  assert.equal(esm.stdout.trim().replaceAll('\r',''), 'loaded 42 21\ntrue true\nba7816bf\nloaded');
  writeFileSync(join(dir, 'missing.mjs'), `import 'missing-package';`);
  const missing = spawnSync(tb, ['missing.mjs'], {cwd:dir, encoding:'utf8', timeout:5000, env:{...process.env, PATH:dir}});
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /missing-package/);
  console.log('Passed native JSC ESM, CommonJS, npm exports, filesystem, hashing, unref and error checks');
  writeFileSync(join(dir, 'worker.mjs'), `
    import {Worker, parentPort, workerData, isMainThread} from 'node:worker_threads';
    import {lookup} from 'node:dns/promises';
    if (isMainThread) {
      const worker = new Worker(new URL(import.meta.url), {workerData:21});
      worker.on('message', value => console.log(value));
      worker.postMessage(2);
    } else {
      const {address} = await lookup('127.0.0.1');
      parentPort.once('message', n => parentPort.postMessage(address + ':' + (n * workerData)));
    }
  `);
  const worker = spawnSync(tb, ['worker.mjs'], {cwd:dir, encoding:'utf8', timeout:5000, env:{...process.env, PATH:dir}});
  assert.equal(worker.status, 0, worker.stderr);
  assert.equal(worker.stdout.trim(), '127.0.0.1:42');
  writeFileSync(join(dir, 'compat.mjs'), `
    import assert from 'node:assert';
    import {createServer, get} from 'node:http';
    import {gzipSync, gunzipSync} from 'node:zlib';
    import {getHeapStatistics} from 'node:v8';
    import {StringDecoder} from 'node:string_decoder';
    import {parse} from 'node:querystring';
    import {PassThrough} from 'node:stream';
    import {pipeline} from 'node:stream/promises';
    // JSC reports live bytes as zero before the first collection.
    const stats = getHeapStatistics();
    assert(stats.total_heap_size > 0 && stats.used_heap_size >= 0);
    assert.deepStrictEqual(parse('x=a&x=b').x, ['a','b']);
    const input = new PassThrough(), output = new PassThrough();
    const p = pipeline(input, output);
    const bytes = gunzipSync(gzipSync('雪'));
    input.write(bytes.subarray(0,1));
    input.end(bytes.subarray(1));
    await p;
    const decoder = new StringDecoder();
    let text = '';
    for await (const chunk of output) text += decoder.write(chunk);
    assert.strictEqual(text + decoder.end(), '雪');
    const server = createServer((req,res) => res.end(req.method + ' ' + req.url));
    server.listen(0, '127.0.0.1', () => {
      get('http://127.0.0.1:' + server.address().port + '/test', res => {
        res.on('data', data => console.log(data.toString()));
        res.on('end', () => server.close());
      });
    });
  `);
  const compat = spawnSync(tb, ['compat.mjs'], {cwd:dir, encoding:'utf8', timeout:5000, env:{...process.env, PATH:dir}});
  assert.equal(compat.status, 0, compat.stderr || String(compat.error));
  assert.equal(compat.stdout.trim(), 'GET /test');
  console.log('Passed native worker messaging, DNS, streaming, gzip and HTTP round trip');
  const server = spawn(tb, ['-e', `
    const server = Bun.serve({port:0, routes:{'/ok':new Response('ready'),'/binary':new Response(Uint8Array.of(0,255,128,42))},
      async fetch(req, server) {
        if (req.method === 'POST') {
          await Bun.sleep(2);
          return Response.json({body:await req.json(), token:req.headers.get('X-Test')}, {status:201});
        }
        if (req.url.endsWith('/stop')) { server.stop(); return new Response('bye'); }
        throw new Error('handler failure');
      }
    });
    console.log(server.url);
  `], {cwd: dir, env: {...process.env, PATH: dir, TB_JSC: join(dir, 'no-shell')}, timeout: 8000});
  try {
    const closed = once(server, 'close');
    const [out] = await Promise.race([once(server.stdout, 'data'), closed]);
    const url = out.toString().trim();
    assert.match(url, /^http:\/\/127\.0\.0\.1:\d+\/$/);
    assert.equal(await (await fetch(url + 'ok')).text(), 'ready');
    assert.deepEqual(new Uint8Array(await (await fetch(url + 'binary')).arrayBuffer()), Uint8Array.of(0,255,128,42));
    assert.equal((await fetch(url + 'error')).status, 500);
    const body = {message: '雪 "quotes" \\ and new\nlines'};
    const response = await fetch(url, {method:'POST', headers:{'X-Test':'token'}, body:JSON.stringify(body)});
    assert.equal(response.status, 201);
    assert.deepEqual(await response.json(), {body, token:'token'});
    assert.equal(await (await fetch(url + 'stop')).text(), 'bye');
    assert.deepEqual(await closed, [0, null]);
    console.log('Passed native Bun.serve routes, errors, async POST, JSON and stop with empty PATH');
  } finally {
    server.kill();
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
