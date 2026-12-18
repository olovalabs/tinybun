(() => {
  'use strict';
  const host = globalThis.__tbHost;
  function node(...args) {
    const result = host('node', JSON.stringify(args));
    if (result[0] === '!') {
      const error = new Error(result.slice(1));
      const code = /^([A-Z]+):/.exec(error.message)?.[1];
      if (code) {
        error.code = code;
        error.syscall = args[0];
        if (typeof args[1] === 'string') error.path = args[1];
      }
      throw error;
    }
    return JSON.parse(result);
  }
  globalThis.__tbNode = node;
  globalThis.global = globalThis;
  const builtins = globalThis.__tbBuiltins = Object.create(null);
  const init = node('init');
  const windows = init.platform === 'win32';
  const unsupported = api => { throw new Error(`${api} is not supported by TinyBun`); };
  const encoding = (name = 'utf8') => {
    switch (String(name).toLowerCase()) {
      case 'utf8': case 'utf-8': case '': return 'utf8';
      case 'utf16le': case 'utf-16le': case 'ucs2': case 'ucs-2': return 'utf16le';
      case 'binary': case 'latin1': return 'latin1';
      case 'base64': case 'base64url': case 'hex': case 'ascii': return name.toLowerCase();
      default: throw new TypeError(`Unknown encoding: ${name}`);
    }
  };
  function bytes(input) {
    if (input instanceof Uint8Array) return input;
    if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    if (input instanceof ArrayBuffer) return new Uint8Array(input);
    throw new TypeError('Expected a buffer or byte array');
  }
  function binary(input) {
    const data = bytes(input);
    let text = '';
    for (let i = 0; i < data.length; i += 8192) text += String.fromCharCode(...data.subarray(i, i + 8192));
    return text;
  }
  function copyBytes(text, dest, offset = 0) {
    for (let i = 0; i < text.length; i++) dest[offset + i] = text.charCodeAt(i);
    return dest;
  }
  function transcode(text, from, to) {
    if (from === to) return text;
    return node('transcode', text.toWellFormed(), from, to);
  }
  class Buffer extends Uint8Array {
    static from(input, arg, length) {
      if (typeof input === 'string') {
        const text = transcode(input, encoding(arg), 'latin1');
        return copyBytes(text, new Buffer(text.length));
      }
      if (input instanceof ArrayBuffer) return new Buffer(input, arg, length);
      if (input?.type === 'Buffer' && Array.isArray(input.data)) input = input.data;
      if (!input || typeof input !== 'object') throw new TypeError('Expected a string, buffer or array');
      return new Buffer(input);
    }
    static alloc(size, fill, enc) {
      const data = new Buffer(size);
      return fill === undefined ? data : data.fill(fill, 0, size, enc);
    }
    static allocUnsafe(size) { return new Buffer(size); }
    static allocUnsafeSlow(size) { return new Buffer(size); }
    static isBuffer(input) { return input instanceof Buffer; }
    static isEncoding(name) {
      if (!name) return false;
      try { encoding(name); return true; } catch { return false; }
    }
    static byteLength(input, enc) {
      if (typeof input !== 'string') return bytes(input).byteLength;
      const fmt = encoding(enc);
      if (fmt === 'ascii' || fmt === 'latin1') return input.length;
      if (fmt === 'utf16le') return input.length * 2;
      return transcode(input, fmt, 'latin1').length;
    }
    static concat(list, size = list.reduce((n, buf) => n + buf.byteLength, 0)) {
      const dest = new Buffer(size);
      let offset = 0;
      for (const buf of list) {
        if (offset >= size) break;
        dest.set(bytes(buf).subarray(0, size - offset), offset);
        offset += buf.byteLength;
      }
      return dest;
    }
    slice(start, end) { return this.subarray(start, end); }
    write(text, offset = 0, length, enc) {
      if (typeof offset === 'string') { enc = offset; offset = 0; }
      if (typeof length === 'string') { enc = length; length = undefined; }
      if (!Number.isInteger(offset) || offset < 0 || offset > this.length) throw new RangeError('Invalid offset');
      length ??= this.length - offset;
      if (!Number.isInteger(length) || length < 0) throw new RangeError('Invalid length');
      length = Math.min(length, this.length - offset);
      const fmt = encoding(enc);
      if (fmt === 'utf16le') {
        const units = Math.min(text.length, Math.floor(length / 2));
        const view = new DataView(this.buffer, this.byteOffset + offset, length);
        for (let i = 0; i < units; i++) view.setUint16(i * 2, text.charCodeAt(i), true);
        return units * 2;
      }
      const data = Buffer.from(text, fmt);
      let n = Math.min(data.length, length);
      if (fmt === 'utf8' && n < data.length) while (n && (data[n] & 192) === 128) n--;
      this.set(data.subarray(0, n), offset);
      return n;
    }
    fill(value, start = 0, end = this.length, enc) {
      if (typeof value === 'number') return super.fill(value, start, end);
      const pattern = Buffer.from(value, enc);
      if (!pattern.length) return super.fill(0, start, end);
      if (start < 0 || end > this.length) throw new RangeError('Buffer range out of bounds');
      for (let i = start; i < end; i++) this[i] = pattern[(i - start) % pattern.length];
      return this;
    }
    copy(target, offset = 0, start = 0, end = this.length) {
      const data = this.subarray(start, Math.min(end, start + target.length - offset));
      target.set(data, offset);
      return data.length;
    }
    readUInt16BE(offset = 0) { return new DataView(this.buffer,this.byteOffset,this.length).getUint16(offset); }
    readUInt32BE(offset = 0) { return new DataView(this.buffer,this.byteOffset,this.length).getUint32(offset); }
    writeUInt16BE(value, offset = 0) { return this.writeUIntBE(value, offset, 2); }
    writeUIntBE(value, offset, size) {
      if (size < 1 || size > 6 || offset < 0 || offset+size > this.length || value < 0 || value >= 256 ** size) throw new RangeError('Invalid unsigned integer write');
      for (let i = size - 1; i >= 0; i--) { this[offset+i] = value & 255; value = Math.floor(value / 256); }
      return offset + size;
    }
    static compare(a, b) {
      if (!(a instanceof Uint8Array && b instanceof Uint8Array)) throw new TypeError('Expected Uint8Array');
      const len = Math.min(a.length, b.length);
      for (let i = 0; i < len; i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
      return Math.sign(a.length - b.length);
    }
    compare(other, start = 0, end = other.length, from = 0, to = this.length) {
      if (start < 0 || from < 0 || end > other.length || to > this.length) throw new RangeError('Invalid buffer bounds');
      return Buffer.compare(this.subarray(from, to), other.subarray(start, end));
    }
    equals(other) { return this.length === other.length && this.every((c, i) => c === other[i]); }
    toString(enc, start = 0, end = this.length) {
      return transcode(binary(this.subarray(Math.max(0, start), Math.max(0, end))), 'latin1', encoding(enc));
    }
    toJSON() { return { type: 'Buffer', data: Array.from(this) }; }
  }
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(input = '') {
      const text = transcode(String(input), 'utf8', 'latin1');
      return copyBytes(text, new Uint8Array(text.length));
    }
  }
  class TextDecoder {
    constructor(name = 'utf-8', options = {}) {
      if (encoding(name) !== 'utf8') unsupported(`TextDecoder(${name})`);
      this.encoding = 'utf-8';
      this.fatal = !!options.fatal;
      this.ignoreBOM = !!options.ignoreBOM;
    }
    decode(input, options) {
      if (options?.stream) unsupported('TextDecoder streaming');
      if (input === undefined) return '';
      const text = transcode(binary(input), 'latin1', this.fatal ? 'utf8-strict' : 'utf8');
      return !this.ignoreBOM && text.startsWith('\ufeff') ? text.slice(1) : text;
    }
  }
  const atob = input => transcode(String(input), 'base64', 'latin1');
  const btoa = input => {
    const text = String(input);
    if (/[^\x00-\xff]/.test(text)) throw new TypeError('Expected a Latin-1 string');
    return transcode(text, 'latin1', 'base64');
  };
  builtins.buffer = { Buffer, atob, btoa };
  Object.assign(globalThis, builtins.buffer, { TextEncoder, TextDecoder });

  const performance = globalThis.performance = {
    timeOrigin: init.timeOrigin,
    now: () => node('now') / 1e6,
  };
  builtins.perf_hooks = { performance };
  function hrtime(previous = [0, 0]) {
    const ns = node('now') - (previous[0] * 1e9 + previous[1]);
    const s = Math.floor(ns / 1e9);
    return [s, ns - s * 1e9];
  }
  hrtime.bigint = () => BigInt(host('node', '["now"]'));
  function nextTick(callback, ...args) {
    if (typeof callback !== 'function') throw new TypeError('Expected a callback');
    Promise.resolve().then(() => callback(...args));
  }
  globalThis.queueMicrotask ??= callback => nextTick(callback);
  function stream(fd) {
    const stream = { fd, isTTY: init.tty[fd] };
    if (fd !== 0) stream.write = (chunk, enc, callback) => {
      if (typeof enc === 'function') { callback = enc; enc = undefined; }
      writeFileSync(fd, chunk, enc);
      if (callback) nextTick(callback);
      return true;
    };
    return stream;
  }
  const process = builtins.process = globalThis.process;
  Object.assign(process, {
    argv0: process.argv[0], execPath: process.argv[0], execArgv: [],
    platform: init.platform, arch: init.arch, env: init.env,
    version: `v${init.version}`, versions: { tinybun: init.version, node: 'unavailable' },
    stdin: stream(0), stdout: stream(1), stderr: stream(2),
    cwd: () => node('cwd'), chdir: dir => { node('chdir', dir); },
    uptime: () => performance.now() / 1000, hrtime, nextTick,
    getBuiltinModule: name => builtins[name.replace(/^node:/, '')],
    setSourceMapsEnabled() { unsupported('process.setSourceMapsEnabled'); },
    exit(code = process.exitCode ?? 0) {
      process.exitCode = code;
      process.emit?.('exit', process.exitCode);
      node('exit');
    },
  });
  let exitCode;
  Object.defineProperty(process, 'exitCode', {
    enumerable: true,
    get() { return exitCode; },
    set(code) {
      if (typeof code === 'string' && code.trim()) code = Number(code);
      if (code != null && !Number.isInteger(code)) throw new TypeError('Exit code must be an integer');
      node('exitCode', code & 255);
      exitCode = code ?? undefined;
    },
  });

  function pathString(value) {
    if (typeof value !== 'string') throw new TypeError('Expected a string path');
    return value;
  }
  function paths(win) {
    const sep = win ? '\\' : '/';
    const clean = s => win ? pathString(s).replaceAll('/', sep) : pathString(s);
    const rootOf = win
      ? s => /^(?:\\\\[^\\]+\\+[^\\]+\\?|[a-z]:\\?|\\)/i.exec(s)?.[0] ?? ''
      : s => s.startsWith('/') ? '/' : '';
    const same = (a, b) => win ? a.toLowerCase() === b.toLowerCase() : a === b;
    const absolute = root => root.endsWith(sep) || (win && root.startsWith('\\\\'));
    function normalize(input) {
      const s = clean(input);
      const root = rootOf(s);
      const parts = [];
      for (const part of s.slice(root.length).split(sep)) {
        if (!part || part === '.') continue;
        if (part !== '..') parts.push(part);
        else if (parts.length && parts.at(-1) !== '..') parts.pop();
        else if (!absolute(root)) parts.push(part);
      }
      if (!parts.length && absolute(root)) return root;
      return root + (parts.join(sep) || '.') + (s.endsWith(sep) ? sep : '');
    }
    function resolve(...args) {
      let s = '';
      for (let i = args.length - 1; i >= -1; --i) {
        const part = clean(i === -1 ? process.cwd() : args[i]);
        if (!part) continue;
        s = s ? part + sep + s : part;
        if (absolute(rootOf(part))) break;
      }
      s = normalize(s);
      return s.endsWith(sep) && s !== rootOf(s) ? s.slice(0, -1) : s;
    }
    function relative(from, to) {
      from = resolve(from);
      to = resolve(to);
      if (!same(rootOf(from), rootOf(to))) return to;
      const parts = s => s.slice(rootOf(s).length).split(sep).filter(Boolean);
      const a = parts(from), b = parts(to);
      let i = 0;
      while (i < a.length && i < b.length && same(a[i], b[i])) i++;
      return [...Array(a.length - i).fill('..'), ...b.slice(i)].join(sep);
    }
    function parse(input) {
      const s = clean(input);
      const root = rootOf(s);
      let end = s.length;
      while (end > root.length && s[end - 1] === sep) end--;
      const start = Math.max(root.length, s.lastIndexOf(sep, end - 1) + 1);
      const base = s.slice(start, end);
      const dir = start <= root.length ? root : s.slice(0, start - 1);
      const dot = base.lastIndexOf('.');
      const ext = dot > 0 && base !== '..' ? base.slice(dot) : '';
      return { root, dir, base, ext, name: base.slice(0, base.length - ext.length) };
    }
    return {
      sep, delimiter: win ? ';' : ':', normalize, resolve, relative, parse,
      isAbsolute: s => absolute(rootOf(clean(s))),
      join: (...parts) => normalize(parts.map(pathString).filter(Boolean).join(sep)),
      dirname(s) {
        const { dir } = parse(s);
        if (!win && dir === '/' && s.startsWith('//') && !s.startsWith('///')) return '//';
        return dir || '.';
      },
      basename(s, suffix = '') {
        const { base } = parse(s);
        return suffix && base.endsWith(suffix) ? base.slice(0, -suffix.length) : base;
      },
      extname: s => parse(s).ext,
      format({ root = '', dir = root, base, name = '', ext = '' }) {
        base ??= name + (ext && !ext.startsWith('.') ? '.' : '') + ext;
        return dir && dir !== root ? dir + sep + base : dir + base;
      },
    };
  }
  const posix = builtins['path/posix'] = paths(false);
  const win32 = builtins['path/win32'] = paths(true);
  const path = builtins.path = windows ? win32 : posix;
  Object.assign(posix, { posix, win32 });
  Object.assign(win32, { posix, win32 });

  const formEncode = value => encodeURIComponent(value).replace(/%20/g, '+')
    .replace(/[!'()~]/g, c => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  const formDecode = value => decodeURIComponent(value.replaceAll('+', ' '));
  class URLSearchParams {
    #pairs = [];
    #changed;
    constructor(input = '', changed) {
      if (typeof input === 'string') {
        for (const field of input.replace(/^\?/, '').split('&')) {
          if (!field) continue;
          const i = field.indexOf('=');
          this.append(formDecode(i < 0 ? field : field.slice(0, i)), formDecode(i < 0 ? '' : field.slice(i + 1)));
        }
      } else {
        for (const [k, v] of input[Symbol.iterator] ? input : Object.entries(input)) this.append(k, v);
      }
      this.#changed = changed;
    }
    get size() { return this.#pairs.length; }
    append(k, v) { this.#pairs.push([String(k), String(v)]); this.#changed?.(this.toString()); }
    delete(k, v) {
      this.#pairs = this.#pairs.filter(([key, value]) => key !== String(k) || (v !== undefined && value !== String(v)));
      this.#changed?.(this.toString());
    }
    get(k) { return this.#pairs.find(([key]) => key === String(k))?.[1] ?? null; }
    getAll(k) { return this.#pairs.filter(([key]) => key === String(k)).map(pair => pair[1]); }
    has(k, v) { return this.#pairs.some(([key, value]) => key === String(k) && (v === undefined || value === String(v))); }
    set(k, v) {
      const pair = this.#pairs.find(([key]) => key === String(k));
      if (!pair) return this.append(k, v);
      pair[1] = String(v);
      this.#pairs = this.#pairs.filter(p => p === pair || p[0] !== String(k));
      this.#changed?.(this.toString());
    }
    sort() { this.#pairs.sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0); this.#changed?.(this.toString()); }
    *entries() { for (const [k, v] of this.#pairs) yield [k, v]; }
    *keys() { for (const [k] of this.#pairs) yield k; }
    *values() { for (const [, v] of this.#pairs) yield v; }
    [Symbol.iterator]() { return this.entries(); }
    forEach(cb, self) { for (const [k, v] of this.#pairs) cb.call(self, v, k, this); }
    toString() { return this.#pairs.map(([k, v]) => formEncode(k) + '=' + formEncode(v)).join('&'); }
  }
  function urlPath(input) {
    const parts = input.split('/');
    const result = [];
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      const dot = part.replace(/%2e/ig, '.');
      if (dot === '.' || dot === '..') {
        if (dot === '..' && result.length > 1) result.pop();
        if (i === parts.length - 1) result.push('');
      } else result.push(part);
    }
    return result.join('/').replace(/[\x00-\x20"<>`{}\x7f-\u{10ffff}]/gu, encodeURIComponent);
  }
  class URL {
    #query = '';
    #params;
    #authority;
    constructor(input, base) {
      let text = String(input).trim();
      if (!/^[a-z][\w+.-]*:/i.test(text)) {
        if (base === undefined) throw new TypeError(`Invalid URL: ${text}`);
        const prev = base instanceof URL ? base : new URL(base);
        let prefix = prev.protocol + '//' + prev.host;
        if (text.startsWith('//')) prefix = prev.protocol;
        else if (text.startsWith('?')) prefix += prev.pathname;
        else if (!text || text.startsWith('#')) prefix += prev.pathname + prev.search;
        else if (!text.startsWith('/')) prefix += prev.pathname.slice(0, prev.pathname.lastIndexOf('/') + 1);
        text = prefix + text;
      }
      const match = /^([a-z][\w+.-]*:)(?:\/\/([^/?#]*))?([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(text);
      if (!match) throw new TypeError(`Invalid URL: ${text}`);
      this.protocol = match[1].toLowerCase();
      const file = this.protocol === 'file:';
      this.#authority = match[2] !== undefined || file;
      const auth = /^(?:([^:@]*)(?::([^@]*))?@)?(\[[^\]]+\]|[^:\s]*)(?::(\d*))?$/.exec(match[2] ?? '');
      if (!auth || (file && /[@:]/.test(match[2] ?? ''))) throw new TypeError('Invalid URL authority');
      this.username = auth[1] ?? '';
      this.password = auth[2] ?? '';
      this.hostname = auth[3].toLowerCase();
      if (file && this.hostname === 'localhost') this.hostname = '';
      this.port = auth[4] ?? '';
      if (+this.port > 65535 || (!this.hostname && /^(?:https?|wss?):$/.test(this.protocol))) throw new TypeError('Invalid URL host');
      if ((this.port === '80' && /^(?:http|ws):$/.test(this.protocol)) ||
          (this.port === '443' && /^(?:https|wss):$/.test(this.protocol))) this.port = '';
      this.pathname = this.#authority ? urlPath(match[3].startsWith('/') ? match[3] : '/' + match[3]) : match[3];
      this.search = match[4] ?? '';
      this.hash = match[5] ?? '';
    }
    get host() { return this.hostname + (this.port && ':' + this.port); }
    get origin() { return /^(?:https?|wss?|ftp):$/.test(this.protocol) ? this.protocol + '//' + this.host : 'null'; }
    get search() { return this.#query; }
    set search(value) {
      this.#query = value ? '?' + String(value).replace(/^\?/, '') : '';
      this.#params = undefined;
    }
    get searchParams() {
      return this.#params ??= new URLSearchParams(this.search, s => { this.#query = s ? '?' + s : ''; });
    }
    get href() {
      const auth = this.username || this.password ? this.username + (this.password && ':' + this.password) + '@' : '';
      return this.protocol + (this.#authority ? '//' + auth + this.host : '') + this.pathname + this.search + this.hash;
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static canParse(input, base) { try { new URL(input, base); return true; } catch { return false; } }
  }
  function fileURLToPath(input, options) {
    const url = input instanceof URL ? input : new URL(input);
    if (url.protocol !== 'file:') throw new TypeError('Expected a file: URL');
    const win = options?.windows ?? windows;
    if (/%2f/i.test(url.pathname) || (win && /%5c/i.test(url.pathname))) throw new TypeError('Encoded separator in file URL');
    const name = decodeURIComponent(url.pathname);
    if (name.includes('\0')) throw new TypeError('Null byte in file URL');
    if (win) {
      if (url.hostname) return '\\\\' + url.hostname + name.replaceAll('/', '\\');
      if (!/^\/[a-z]:\//i.test(name)) throw new TypeError('Expected an absolute file URL');
      return name.slice(1).replaceAll('/', '\\');
    }
    if (url.hostname) throw new TypeError('Expected a local file URL');
    return name;
  }
  function pathToFileURL(input, options) {
    const win = options?.windows ?? windows;
    const style = win ? win32 : posix;
    let name = style.resolve(input);
    if (input.endsWith(style.sep) && !name.endsWith(style.sep)) name += style.sep;
    if (win) name = name.replaceAll('\\', '/');
    const prefix = win && name.startsWith('//') ? 'file:' : win ? 'file:///' : 'file://';
    return new URL(prefix + encodeURI(name).replaceAll('#', '%23').replaceAll('?', '%3F'));
  }
  builtins.url = {
    URL, URLSearchParams, fileURLToPath, pathToFileURL,
    resolve: (base, input) => new URL(input, base).href,
    parse(input, parseQuery = false) {
      const absolute = /^[a-z][\w+.-]*:/i.test(input);
      const url = new URL(input, 'http://localhost/');
      const pathname = absolute ? url.pathname : input.split(/[?#]/)[0];
      return {
        href: absolute ? url.href : input, protocol: absolute ? url.protocol : null,
        host: absolute ? url.host : null, hostname: absolute ? url.hostname : null,
        port: url.port || null, pathname, path: pathname + url.search,
        search: url.search || null, hash: url.hash || null,
        query: parseQuery ? Object.fromEntries(url.searchParams) : url.search.slice(1) || null,
      };
    },
    format(url) {
      if (typeof url === 'string') return url;
      if (url instanceof URL) return url.href;
      const host = url.host ?? (url.hostname ? url.hostname + (url.port ? ':' + url.port : '') : '');
      const query = url.search || (url.query ? '?' + new URLSearchParams(url.query) : '');
      return (url.protocol || '') + (host ? '//' + host : '') + (url.pathname || '') + query + (url.hash || '');
    },
  };
  Object.assign(globalThis, { URL, URLSearchParams });

  function filename(value) {
    if (value instanceof URL) return fileURLToPath(value);
    if (value instanceof Uint8Array) return transcode(binary(value), 'latin1', 'utf8-strict');
    return pathString(value);
  }
  const fileOrFd = value => typeof value === 'number' ? value : filename(value);
  const optionEncoding = opts => typeof opts === 'string' ? opts : opts?.encoding;
  function mode(value, fallback) {
    if (value == null) return fallback;
    if (typeof value === 'string' && /^[0-7]+$/.test(value)) return parseInt(value, 8);
    if (Number.isInteger(value) && value >= 0) return value;
    throw new TypeError('Expected a file mode');
  }
  class FileType {
    #kind;
    constructor(kind) { this.#kind = kind; }
    isFile() { return this.#kind === 'File'; }
    isDirectory() { return this.#kind === 'Directory'; }
    isSymbolicLink() { return this.#kind === 'SymbolicLink'; }
    isSocket() { return this.#kind === 'Socket'; }
    isFIFO() { return this.#kind === 'FIFO'; }
    isBlockDevice() { return this.#kind === 'BlockDevice'; }
    isCharacterDevice() { return this.#kind === 'CharacterDevice'; }
  }
  class Dirent extends FileType {
    constructor(name, kind, parent) {
      super(kind);
      this.name = name;
      this.parentPath = parent;
      this.path = parent;
    }
  }
  class Stats extends FileType {
    constructor({ kind, ...values }) {
      super(kind);
      Object.assign(this, values);
      for (const key of ['mtime', 'atime', 'ctime', 'birthtime']) this[key] = new Date(this[key + 'Ms']);
    }
  }
  function stat(op, file, opts) {
    if (opts?.bigint) unsupported('BigInt filesystem stats');
    try { return new Stats(node(op, file)); }
    catch (error) {
      if (opts?.throwIfNoEntry === false && error.code === 'ENOENT') return undefined;
      throw error;
    }
  }
  function writeFileSync(file, data, opts, defaultFlag = 'w') {
    const text = typeof data === 'string';
    node('writeFile', fileOrFd(file), text ? data.toWellFormed() : binary(data),
      text ? encoding(optionEncoding(opts) ?? 'utf8') : 'latin1', opts?.flag ?? defaultFlag, mode(opts?.mode, 0o666));
  }
  function range(buf, offset, length) {
    if (!Number.isInteger(offset) || !Number.isInteger(length) || offset < 0 || length < 0 || offset + length > buf.length)
      throw new RangeError('Buffer range out of bounds');
  }
  function readSync(fd, buffer, offset = 0, length, position = null) {
    const buf = bytes(buffer);
    if (typeof offset === 'object') ({ offset = 0, length, position = null } = offset);
    length ??= buf.length - offset;
    range(buf, offset, length);
    const text = node('read', fd, length, position);
    copyBytes(text, buf, offset);
    return text.length;
  }
  function writeSync(fd, data, offset, length, position = null) {
    if (typeof data === 'string') return node('write', fd, data.toWellFormed(), encoding(length), offset ?? null);
    const buf = bytes(data);
    offset ??= 0;
    length ??= buf.length - offset;
    range(buf, offset, length);
    return node('write', fd, binary(buf.subarray(offset, offset + length)), 'latin1', position);
  }
  function encodedName(name, opts) {
    const enc = optionEncoding(opts);
    if (enc === 'buffer') return Buffer.from(name);
    return enc && encoding(enc) !== 'utf8' ? transcode(name, 'utf8', encoding(enc)) : name;
  }
  const constants = Object.freeze({ F_OK: 0, R_OK: 4, W_OK: 2, X_OK: 1, COPYFILE_EXCL: 1 });
  const promises = builtins['fs/promises'] = { constants };
  const fs = builtins.fs = {
    constants, promises, Stats, Dirent, readSync, writeSync, writeFileSync,
    accessSync(file, mode = 0) { node('access', filename(file), mode); },
    existsSync(file) {
      try { return node('exists', filename(file)); }
      catch (err) { if (err instanceof TypeError || err.code === 'EINVAL') return false; throw err; }
    },
    appendFileSync(file, data, opts) { writeFileSync(file, data, opts, 'a'); },
    openSync(file, flags = 'r', permissions) { return node('open', filename(file), flags, mode(permissions, 0o666)); },
    closeSync(fd) { node('close', fd); },
    copyFileSync(file, dest, flags = 0) {
      if (flags & ~constants.COPYFILE_EXCL) unsupported(`copyFile flags ${flags}`);
      node('copyFile', filename(file), filename(dest), !!flags);
    },
    statSync: (file, opts) => stat('stat', filename(file), opts),
    lstatSync: (file, opts) => stat('lstat', filename(file), opts),
    fstatSync: (fd, opts) => stat('fstat', fd, opts),
    mkdirSync(file, opts) {
      const permissions = typeof opts === 'object' ? opts?.mode : opts;
      return node('mkdir', filename(file), !!opts?.recursive, mode(permissions, 0o777)) ?? undefined;
    },
    mkdtempSync(prefix, opts) { return encodedName(node('mkdtemp', filename(prefix)), opts); },
    readFileSync(file, opts) {
      const enc = optionEncoding(opts);
      const text = node('readFile', fileOrFd(file), enc ? encoding(enc) : 'latin1', opts?.flag ?? 'r');
      return enc ? text : copyBytes(text, new Buffer(text.length));
    },
    readdirSync(file, opts) {
      if (opts?.recursive) unsupported('recursive readdir');
      const dir = filename(file);
      const entries = node('readdir', dir, !!opts?.withFileTypes);
      if (opts?.withFileTypes) return entries.map(([name, kind]) => new Dirent(encodedName(name, opts), kind, dir));
      return optionEncoding(opts) ? entries.map(name => encodedName(name, opts)) : entries;
    },
    readlinkSync: (file, opts) => encodedName(node('readlink', filename(file)), opts),
    realpathSync: (file, opts) => encodedName(node('realpath', filename(file)), opts),
    renameSync(file, dest) { node('rename', filename(file), filename(dest)); },
    rmSync(file, opts) { node('rm', filename(file), !!opts?.recursive, !!opts?.force); },
    rmdirSync(file, opts) {
      if (opts?.recursive) unsupported('recursive rmdir; use rm instead');
      node('rmdir', filename(file));
    },
    unlinkSync(file) { node('unlink', filename(file)); },
  };
  // JSC has one execution thread. Defer callback/promise work to the microtask
  // queue; the filesystem operations themselves are blocking host calls.
  for (const key of Object.keys(fs)) {
    if (!key.endsWith('Sync') || key === 'existsSync') continue;
    const name = key.slice(0, -4);
    const fn = fs[key];
    fs[name] = (...args) => {
      const callback = args.pop();
      if (typeof callback !== 'function') throw new TypeError(`${name} requires a callback`);
      nextTick(() => {
        let value;
        try { value = fn(...args); } catch (error) { callback(error); return; }
        if (name === 'read' || name === 'write') callback(null, value, args[1]);
        else callback(null, value);
      });
    };
    if (!['read', 'write', 'close', 'fstat', 'open'].includes(name)) {
      promises[name] = (...args) => Promise.resolve().then(() => fn(...args));
    }
  }
  fs.realpathSync.native = fs.realpathSync;
  fs.realpath.native = fs.realpath;
  class FileHandle {
    #fd;
    constructor(fd) { this.#fd = fd; }
    get fd() { return this.#fd; }
    async close() { if (this.#fd !== -1) { fs.closeSync(this.#fd); this.#fd = -1; } }
    async stat(opts) { return fs.fstatSync(this.#fd, opts); }
    async readFile(opts) { return fs.readFileSync(this.#fd, opts); }
    async writeFile(data, opts) { fs.writeFileSync(this.#fd, data, opts); }
    async read(buffer = Buffer.alloc(16384), ...args) { return { bytesRead: readSync(this.#fd, buffer, ...args), buffer }; }
    async write(buffer, ...args) { return { bytesWritten: writeSync(this.#fd, buffer, ...args), buffer }; }
  }
  promises.open = async (...args) => new FileHandle(fs.openSync(...args));
})();
