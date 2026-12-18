(() => {
  const host = globalThis.__tbHost;
  const builtin = globalThis.__tbBuiltins;
  const cache = Object.create(null);
  function system(op, data = '') {
    const result = host(op, data);
    if (result?.startsWith('!')) throw new Error(result.slice(1));
    return result;
  }
  function getRandomValues(view) {
    if (!ArrayBuffer.isView(view) || /Float|DataView/.test(view.constructor.name)) throw new TypeError('Expected an integer typed array');
    if (view.byteLength > 65536) throw new RangeError('Maximum of 65536 bytes per call');
    if (view.byteLength) new Uint8Array(view.buffer, view.byteOffset, view.byteLength).set(Buffer.from(system('random', view.byteLength), 'base64'));
    return view;
  }
  function randomBytes(n) {
    const bytes = Buffer.alloc(n);
    for (let start=0; start<n; start+=65536) getRandomValues(bytes.subarray(start,start+65536));
    return bytes;
  }
  function randomUUID() {
    const bytes = randomBytes(16);
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    return bytes.toString('hex').replace(/(.{8})(.{4})(.{4})(.{4})(.{12})/, '$1-$2-$3-$4-$5');
  }
  function hash(name, data, encoding = 'hex') {
    const input = name.toLowerCase().replace('-', '') + ':' + Buffer.from(data).toString('base64');
    const digest = Buffer.from(system('hash', input), 'base64');
    return encoding === 'buffer' ? digest : digest.toString(encoding);
  }
  function createHash(name) {
    const chunks = [];
    return {
      update(value, enc) {chunks.push(Buffer.from(value,enc));return this;},
      digest(enc) {return hash(name,Buffer.concat(chunks),enc ?? 'buffer');}
    };
  }
  function timingSafeEqual(a,b) {
    if (a.byteLength !== b.byteLength) throw new RangeError('Inputs must have equal length');
    const bytes = v => Buffer.from(v.buffer ?? v,v.byteOffset ?? 0,v.byteLength).toString('base64');
    return system('equal',bytes(a)+':'+bytes(b)) === '1';
  }
  builtin.crypto = {hash, createHash, timingSafeEqual, randomBytes, getRandomValues, randomUUID};
  globalThis.crypto = {getRandomValues, randomUUID};
  builtin.tty = {isatty: fd => [process.stdin,process.stdout,process.stderr][fd]?.isTTY === true};
  const isIP = addr => Number(system('ip', addr));
  builtin.net = { isIP, isIPv4: addr => isIP(addr) === 4, isIPv6: addr => isIP(addr) === 6,
    createServer: (...args) => new builtin.http.Server(...args) };
  async function lookup(name, options = {}) {
    const family = typeof options === 'number' ? options : options.family;
    const rows = JSON.parse(system('lookup', name)).map(([address, family]) => ({address, family}))
      .filter(row => !family || row.family === family);
    if (!rows.length) throw new Error(`No address for ${name}`);
    if (options.order === 'ipv4first' || options.verbatim === false) rows.sort((a,b) => a.family - b.family);
    if (options.order === 'ipv6first') rows.sort((a,b) => b.family - a.family);
    return options.all ? rows : rows[0];
  }
  builtin['dns/promises'] = {lookup};
  builtin.dns = { promises: builtin['dns/promises'], lookup(name, opts, callback) {
    if (typeof opts === 'function') { callback = opts; opts = {}; }
    lookup(name, opts).then(value => Array.isArray(value) ? callback(null, value) :
      callback(null, value.address, value.family), callback);
  }};
  builtin.os = {
    platform: () => process.platform, arch: () => process.arch,
    type: () => ({win32:'Windows_NT',linux:'Linux',darwin:'Darwin'})[process.platform] ?? process.platform,
    release: () => system('release'), hostname: () => system('hostname'),
    availableParallelism: () => Number(system('parallelism')),
    tmpdir: () => system('tmp'), homedir: () => system('home'),
    EOL: process.platform === 'win32' ? '\r\n' : '\n'
  };
  const key = name => String(name).replace(/^node:/, '');
  class Module {
    constructor(filename, parent) {
      this.id = this.filename = filename;
      this.exports = {};
      this.loaded = false;
      this.parent = parent;
      this.children = [];
    }
    static isBuiltin(name) { return Object.hasOwn(builtin, key(name)); }
    static createRequire(location) {
      const url = String(location);
      const base = url.startsWith('file:') ? url : builtin.url.pathToFileURL(url).href;
      function resolve(spec) {
        if (typeof spec !== 'string') throw new TypeError('Expected a module specifier');
        const path = host('resolve', JSON.stringify([spec, base]));
        if (path.startsWith('!')) throw Object.assign(new Error(path.slice(1)), { code: 'MODULE_NOT_FOUND' });
        return path;
      }
      function require(spec) {
        if (Module.isBuiltin(spec)) return builtin[key(spec)];
        const filename = resolve(spec);
        if (cache[filename]) return cache[filename].exports;
        const parent = cache[builtin.url.fileURLToPath(base)];
        const mod = new Module(filename, parent);
        cache[filename] = mod;
        try {
          if (filename.endsWith('.node')) {
            mod.exports = host('addon', filename);
            if (typeof mod.exports === 'string' && mod.exports.startsWith('!')) throw new Error(mod.exports.slice(1));
            mod.loaded = true;
            parent?.children.push(mod);
            return mod.exports;
          }
          const source = builtin.fs.readFileSync(filename, 'utf8').replace(/^\uFEFF/, '');
          if (filename.endsWith('.json')) mod.exports = JSON.parse(source);
          else {
            const fn = new Function('exports','require','module','__filename','__dirname',source.replace(/^#!/, '//'));
            mod.require = Module.createRequire(filename);
            fn.call(mod.exports, mod.exports, mod.require, mod, filename, builtin.path.dirname(filename));
          }
          mod.loaded = true;
          parent?.children.push(mod);
          return mod.exports;
        } catch (error) {
          delete cache[filename];
          throw error;
        }
      }
      require.cache = cache;
      require.resolve = resolve;
      return require;
    }
  }
  globalThis.__tbReportError = error => {
    process.exitCode = 1;
    const seen = new Set();
    console.error(String(error), error?.stack ?? '');
    for (let cause = error?.cause; cause != null && !seen.has(cause); cause = cause.cause) {
      seen.add(cause);
      console.error('Caused by:', String(cause));
    }
  };
  globalThis.__tbModule = builtin.module = Module;
  Module.Module = Module;
  Module.builtinModules = Object.keys(builtin);
})();
