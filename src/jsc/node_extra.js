(() => {
  'use strict';
  const host = globalThis.__tbHost;
  const modules = globalThis.__tbBuiltins;
  function native(op, data = null) {
    const result = host('extra', JSON.stringify([op, data]));
    if (result.startsWith('!')) {
      const error = new Error(result.slice(1));
      const code = /^([A-Z]+):/.exec(error.message);
      if (code) error.code = code[1];
      throw error;
    }
    return JSON.parse(result);
  }

  // Keep methods enumerable: middleware copies EventEmitter.prototype onto
  // callable objects and invokes the constructor with an explicit receiver.
  const events = Symbol('events');
  function EventEmitter() { this[events] = new Map(); }
  function add(emitter, name, fn, front, once) {
    if (typeof fn !== 'function') throw new TypeError('Expected listener');
    const map = emitter[events] ??= new Map();
    if (map.has('newListener')) emitter.emit('newListener', name, fn);
    const list = map.get(name) ?? [];
    if (once) {
      let fired = false;
      function one(...args) {
        if (fired) return;
        fired = true;
        emitter.removeListener(name, one);
        return fn.apply(emitter, args);
      }
      one.listener = fn;
      list[front ? 'unshift' : 'push'](one);
    } else list[front ? 'unshift' : 'push'](fn);
    map.set(name, list);
    return emitter;
  }
  Object.assign(EventEmitter.prototype, {
    on(name, fn) { return add(this, name, fn, false, false); },
    once(name, fn) { return add(this, name, fn, false, true); },
    prependListener(name, fn) { return add(this, name, fn, true, false); },
    prependOnceListener(name, fn) { return add(this, name, fn, true, true); },
    emit(name, ...args) {
      const list = this[events]?.get(name);
      if (!list?.length) {
        if (name === 'error') throw args[0] instanceof Error ? args[0] : new Error(String(args[0]));
        return false;
      }
      if (list.length === 1) list[0].apply(this, args);
      else for (const listener of list.slice()) listener.apply(this, args);
      return true;
    },
    removeListener(name, fn) {
      const list = this[events]?.get(name);
      if (!list) return this;
      const i = list.findLastIndex(item => item === fn || item.listener === fn);
      if (i !== -1) {
        const [removed] = list.splice(i, 1);
        if (!list.length) this[events].delete(name);
        this.emit('removeListener', name, removed.listener ?? removed);
      }
      return this;
    },
    removeAllListeners(name) {
      if (!this[events]) return this;
      if (!this[events].has('removeListener')) {
        if (arguments.length) this[events].delete(name);
        else this[events].clear();
      } else if (arguments.length) {
        for (const fn of this.rawListeners(name).reverse()) this.removeListener(name, fn);
      } else {
        for (const key of this.eventNames()) if (key !== 'removeListener') this.removeAllListeners(key);
        this.removeAllListeners('removeListener');
      }
      return this;
    },
    eventNames() { return Array.from(this[events]?.keys() ?? []); },
    rawListeners(name) { return this[events]?.get(name)?.slice() ?? []; },
    listeners(name) { return this.rawListeners(name).map(fn => fn.listener ?? fn); },
    listenerCount(name, fn) {
      return fn ? this.listeners(name).filter(item => item === fn).length : this[events]?.get(name)?.length ?? 0;
    },
    setMaxListeners(n) {
      if (!(n >= 0)) throw new RangeError('Invalid listener limit');
      this._maxListeners = n;
      return this;
    },
    getMaxListeners() { return this._maxListeners ?? EventEmitter.defaultMaxListeners; },
  });
  EventEmitter.prototype.addListener = EventEmitter.prototype.on;
  EventEmitter.prototype.off = EventEmitter.prototype.removeListener;
  modules.events = Object.assign(EventEmitter, {
    EventEmitter, defaultMaxListeners: 10,
    getEventListeners: (emitter, name) => emitter.listeners(name),
    listenerCount: (emitter, name) => emitter.listenerCount(name),
    once(emitter, name, { signal } = {}) {
      return new Promise((resolve, reject) => {
        const cleanup = () => {
          emitter.removeListener(name, receive);
          if (name !== 'error') emitter.removeListener('error', fail);
          signal?.removeEventListener('abort', abort);
        };
        const receive = (...args) => { cleanup(); resolve(args); };
        const fail = error => { cleanup(); reject(error); };
        const abort = () => fail(signal.reason);
        if (signal?.aborted) return abort();
        signal?.addEventListener('abort', abort);
        emitter.once(name, receive);
        if (name !== 'error') emitter.once('error', fail);
      });
    },
  });
  const { stdin, stdout, stderr } = process;
  for (const obj of [process, stdin, stdout, stderr]) {
    Object.setPrototypeOf(obj, EventEmitter.prototype);
    EventEmitter.call(obj);
  }

  const styles = Object.assign(Object.create(null), {
    reset: [0, 0], bold: [1, 22], dim: [2, 22], italic: [3, 23], underline: [4, 24],
    blink: [5, 25], inverse: [7, 27], hidden: [8, 28], strikethrough: [9, 29],
    doubleunderline: [21, 24], overlined: [53, 55],
  });
  for (const [i, name] of ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'].entries()) {
    const bg = 'bg' + name[0].toUpperCase() + name.slice(1);
    styles[name] = [30 + i, 39];
    styles[bg] = [40 + i, 49];
    styles[name + 'Bright'] = [90 + i, 39];
    styles[bg + 'Bright'] = [100 + i, 49];
  }
  styles.grey = styles.gray = styles.blackBright;
  styles.bgGrey = styles.bgGray = styles.bgBlackBright;
  function styleText(format, text, { stream = stdout, validateStream = true } = {}) {
    const { FORCE_COLOR, NO_COLOR, NODE_DISABLE_COLORS, TERM } = process.env;
    const enabled = !validateStream || (FORCE_COLOR !== undefined
      ? FORCE_COLOR !== '0' && FORCE_COLOR !== 'false'
      : stream.isTTY && !NO_COLOR && !NODE_DISABLE_COLORS && TERM !== 'dumb');
    let open = '', close = '';
    for (const name of Array.isArray(format) ? format : [format]) {
      if (!styles[name]) throw new TypeError(`Unknown style: ${name}`);
      if (enabled) {
        const [start, end] = styles[name];
        open += `\x1b[${start}m`;
        close = `\x1b[${end}m` + close;
      }
    }
    return open + text + close;
  }
  function stripVTControlCharacters(text) {
    return text.replace(/(?:\x1b\]|\x9d)[\s\S]*?(?:\x07|\x1b\\|\x9c)|(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|\x1b[ -/]*[@-Z\\-_]/g, '');
  }
  function promisify(fn) {
    if (typeof fn !== 'function') throw new TypeError('Expected callback-based function');
    if (fn[promisify.custom]) return fn[promisify.custom];
    function promised(...args) {
      return new Promise((resolve, reject) => fn.call(this, ...args, (err, value) => err ? reject(err) : resolve(value)));
    }
    promised[promisify.custom] = promised;
    return promised;
  }
  promisify.custom = Symbol.for('nodejs.util.promisify.custom');

  function inspect(value, options = {}) {
    const seen = new Set();
    const render = (item, depth) => {
      if (typeof item === 'string') return "'" + JSON.stringify(item).slice(1, -1).replace(/\\"/g, '"').replace(/'/g, "\\'") + "'";
      if (typeof item === 'function') return `[Function${item.name ? ': ' + item.name : ' (anonymous)'}]`;
      if (typeof item === 'bigint') return `${item}n`;
      if (item === null || typeof item !== 'object' || item instanceof RegExp) return String(item);
      if (item instanceof Date) return isNaN(item) ? String(item) : item.toISOString();
      if (item instanceof Error) return item.stack ? `${item}\n${item.stack}` : String(item);
      if (seen.has(item)) return '[Circular]';
      if (options.customInspect !== false && typeof item[inspect.custom] === 'function') return item[inspect.custom](depth, options, inspect);
      const array = Array.isArray(item);
      if (depth < 0) return array ? '[Array]' : '[Object]';
      seen.add(item);
      const parts = Object.keys(item).map(key => {
        const descriptor = Object.getOwnPropertyDescriptor(item, key);
        const child = descriptor.get ? '[Getter]' : render(descriptor.value, depth - 1);
        return array ? child : `${/^[\w$]+$/.test(key) ? key : render(key)}: ${child}`;
      });
      seen.delete(item);
      const body = parts.length ? ` ${parts.join(', ')} ` : '';
      return array ? `[${body}]` : `{${body}}`;
    };
    return render(value, options.depth === null ? Infinity : options.depth ?? 2);
  }
  inspect.custom = Symbol.for('nodejs.util.inspect.custom');
  inspect.colors = styles;
  function formatWithOptions(options, ...args) {
    let i = 0, result = '';
    if (typeof args[0] === 'string') {
      i++;
      result = args.length === 1 ? args[0] : args[0].replace(/%[scdifjoO%]/g, token => {
        if (token === '%%') return '%';
        if (i === args.length) return token;
        const value = args[i++];
        switch (token) {
          case '%c': return '';
          case '%s': return value && value.toString === Object.prototype.toString ? inspect(value, options) : String(value);
          case '%d': return String(Number(value));
          case '%i': return String(parseInt(value));
          case '%f': return String(parseFloat(value));
          case '%j': try { return JSON.stringify(value); } catch (e) { if (e instanceof TypeError && /circular|cyclic/i.test(e.message)) return '[Circular]'; throw e; }
          default: return inspect(value, options);
        }
      });
    }
    for (; i < args.length; i++) result += (i ? ' ' : '') + (typeof args[i] === 'string' ? args[i] : inspect(args[i], options));
    return result;
  }
  function isDeepStrictEqual(a, b, seen = new Map()) {
    if (Object.is(a, b)) return true;
    if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    if (seen.has(a)) return seen.get(a) === b;
    if (a instanceof Date && !Object.is(+a, +b)) return false;
    if (a instanceof RegExp && (String(a) !== String(b) || a.lastIndex !== b.lastIndex)) return false;
    if (Array.isArray(a) && a.length !== b.length) return false;
    if (a instanceof ArrayBuffer) return isDeepStrictEqual(new Uint8Array(a), new Uint8Array(b), seen);
    if (a instanceof Error && (a.name !== b.name || a.message !== b.message)) return false;
    seen.set(a, b);
    try {
      if (a instanceof Set || a instanceof Map) {
        if (a.size !== b.size) return false;
        const right = [...b];
        for (const item of a) {
          const i = right.findIndex(other => isDeepStrictEqual(item, other, seen));
          if (i < 0) return false;
          right.splice(i, 1);
        }
      }
      const keys = obj => Reflect.ownKeys(obj).filter(key => Object.prototype.propertyIsEnumerable.call(obj, key));
      const left = keys(a);
      return left.length === keys(b).length && left.every(key => Object.hasOwn(b, key) && isDeepStrictEqual(a[key], b[key], seen));
    } finally { seen.delete(a); }
  }
  function parseEnv(source) {
    const env = Object.create(null);
    const lines = /^[ \t]*(?:export[ \t]+)?([\w.-]+)[ \t]*=[ \t]*(?:"((?:\\.|[^"\\])*)"|'([^']*)'|`([^`]*)`|([^#\n]*))[^\n]*$/gm;
    for (const [, key, double, single, tick, bare] of source.replace(/\r\n?/g, '\n').matchAll(lines)) {
      env[key] = double?.replace(/\\n/g, '\n') ?? single ?? tick ?? bare.trim();
    }
    return env;
  }
  modules.util = {
    types: {
      isAnyArrayBuffer: v => v instanceof ArrayBuffer || (typeof SharedArrayBuffer !== 'undefined' && v instanceof SharedArrayBuffer),
      isUint8Array: v => v instanceof Uint8Array,
      isTypedArray: v => ArrayBuffer.isView(v) && !(v instanceof DataView),
    },
    styleText, stripVTControlCharacters, inspect, formatWithOptions, format: (...args) => formatWithOptions({}, ...args),
    isDeepStrictEqual, parseEnv, promisify, TextEncoder: globalThis.TextEncoder, TextDecoder: globalThis.TextDecoder,
  };

  class Readable extends EventEmitter {
    constructor(options = {}) {
      super();
      this.readableHighWaterMark = options.highWaterMark ?? (options.objectMode ? 16 : 65536);
      if (options.read) this._read = options.read;
      this.on('newListener', name => {
        if (name === 'data' && this._read && !this.reading && !this.scheduled) {
          this.scheduled = true;
          process.nextTick(() => this.resume());
        }
      });
    }
    static from(source) {
      return new Readable({async read() {
        for await (const item of source) { if (this.destroyed) return; this.push(item); }
        this.push(null);
      }});
    }
    resume() {
      if (!this._read || this.readableEnded || this.destroyed || this.reading) return this;
      this.scheduled = false;
      Promise.resolve(this._read(this.readableHighWaterMark)).then(() => {
        if (!this.destroyed && !this.readableEnded && this._pushed) {
          this._pushed = false;
          this.resume();
        }
      }, err => this.destroy(err));
      return this;
    }
    push(value) {
      if (this.destroyed) return false;
      if (value === null) {
        this.readableEnded = true;
        this.emit('end');
        this.destroy();
        return false;
      }
      this._pushed = true;
      this.emit('data', this.encoding ? Buffer.from(value).toString(this.encoding) : value);
      return !this.destroyed;
    }
    destroy(err) {
      if (!this.destroyed) {
        this.destroyed = true;
        if (err) this.emit('error', err);
        this.emit('close');
      }
      return this;
    }
    setEncoding(encoding) { this.encoding = encoding; return this; }
    pipe(dest, { end = true } = {}) {
      const write = chunk => dest.write(chunk);
      const finish = () => { if (end) dest.end(); this.unpipe(dest); };
      (this.pipes ??= new Map()).set(dest, { write, finish });
      this.on('data', write).once('end', finish);
      dest.emit('pipe', this);
      return dest;
    }
    unpipe(dest) {
      if (this.pipes) for (const [target, { write, finish }] of this.pipes) {
        if (!dest || dest === target) {
          this.off('data', write).off('end', finish);
          this.pipes.delete(target);
          target.emit('unpipe', this);
        }
      }
      return this;
    }
    _receive(data) {
      if (!data) { this.readableEnded = true; this.emit('end'); return; }
      const bytes = Buffer.from(data, 'base64');
      this.emit('data', this.encoding ? bytes.toString(this.encoding) : bytes);
    }
  }
  function Writable(options = {}) {
    EventEmitter.call(this);
    this._writableState = {finished:false,errorEmitted:false,needDrain:false,length:0};
    if (options.write) this._write = options.write;
  }
  Object.setPrototypeOf(Writable.prototype, EventEmitter.prototype);
  Object.assign(Writable.prototype, {
    write(data, enc, cb) {
      if (typeof enc === 'function') {cb = enc; enc = undefined;}
      if (this.writableEnded) throw Error('write after end');
      this._write(data, enc ?? 'utf8', error => {
        if (error) this.emit('error', error);
        cb?.(error);
      });
      return true;
    },
    end(data, enc, cb) {
      if (typeof data === 'function') {cb = data; data = undefined;}
      if (typeof enc === 'function') cb = enc;
      if (data != null) this.write(data, typeof enc === 'string' ? enc : undefined);
      this.writableEnded = true;
      if (this._writableState) this._writableState.finished = true;
      this.emit('finish');
      cb?.();
      return this;
    },
    destroy: Readable.prototype.destroy,
  });
  class Duplex extends Readable {
    constructor(options) { super(options); if (options?.write) this._write = options.write; }
  }
  Object.assign(Duplex.prototype, Writable.prototype);
  modules.stream = {Readable, Writable, Duplex};
  process.kill = (pid, signal = 'SIGTERM') => native('signal', [pid, String(signal)]);
  const fs = modules.fs;
  fs.createReadStream = (path, options = {}) => new Readable({read() {
    const bytes = fs.readFileSync(path);
    this.push(bytes.subarray(options.start ?? 0, options.end === undefined ? bytes.length : options.end + 1));
    this.push(null);
  }});
  class FSWatcher extends EventEmitter {
    constructor(path, options, listener) {
      super();
      if (listener) this.on('change', listener);
      const dir = fs.statSync(path).isDirectory();
      const snapshot = () => {
        const names = dir ? fs.readdirSync(path) : [modules.path.basename(path)];
        const entries = new Map();
        for (const name of names) {
          const stat = fs.lstatSync(dir ? modules.path.join(path,name) : path, {throwIfNoEntry:false});
          if (stat) entries.set(name, `${stat.ino}/${stat.mtimeMs}/${stat.size}`);
        }
        return entries;
      };
      let prev = snapshot();
      this.timer = setInterval(() => {
        let next;
        try { next = snapshot(); }
        catch (e) { if (e.code !== 'ENOENT') { this.emit('error', e); return; } next = new Map(); }
        for (const [name, info] of next) {
          if (prev.get(name) !== info) this.emit('change', prev.has(name) ? 'change' : 'rename', name);
        }
        for (const name of prev.keys()) if (!next.has(name)) this.emit('change','rename',name);
        prev = next;
      }, 250);
      if (options?.persistent === false) this.unref();
      options?.signal?.addEventListener('abort', () => this.close(), {once:true});
    }
    close() { if (this.timer) { clearInterval(this.timer); this.timer = null; this.emit('close'); } }
    ref() { this.timer?.ref(); return this; }
    unref() { this.timer?.unref(); return this; }
  }
  fs.FSWatcher = FSWatcher;
  fs.watch = (path, opts, listener) => typeof opts === 'function' ? new FSWatcher(path, {}, opts) : new FSWatcher(path, opts, listener);
  Object.setPrototypeOf(stdin, Readable.prototype);
  let inputTimer;
  function readInput() {
    const chunk = native('input');
    if (chunk === '') stdin.pause();
    if (chunk !== null) stdin._receive(chunk);
    for (const stream of [stdout, stderr]) if (stream.getWindowSize && stream.listenerCount('resize')) {
      const [columns, rows] = stream.getWindowSize();
      if (columns !== stream.columns || rows !== stream.rows) {
        Object.assign(stream, { columns, rows });
        stream.emit('resize');
      }
    }
  }
  Object.assign(stdin, {
    isPaused() { return inputTimer === undefined; },
    pause() { clearInterval(inputTimer); inputTimer = undefined; return this; },
    resume() { if (!this.readableEnded) inputTimer ??= setInterval(readInput, 10); return this; },
  });
  stdin.on('newListener', name => { if (name === 'data') stdin.resume(); });
  if (stdin.isTTY && process.platform !== 'win32') {
    stdin.isRaw = false;
    stdin.setRawMode = enable => { native('raw', !!enable); stdin.isRaw = !!enable; return stdin; };
    process.once('exit', () => { if (stdin.isRaw) stdin.setRawMode(false); });
  }
  for (const stream of [stdout, stderr]) if (stream.isTTY && process.platform !== 'win32') {
    stream.getWindowSize = () => native('size', stream.fd);
    [stream.columns, stream.rows] = stream.getWindowSize();
  }

  const keyReader = Symbol('keypress');
  const specialKeys = {
    '\r': 'return', '\n': 'enter', '\t': 'tab', '\x1b': 'escape', '\x7f': 'backspace', '\b': 'backspace', ' ': 'space',
    '\x1b[A': 'up', '\x1b[B': 'down', '\x1b[C': 'right', '\x1b[D': 'left', '\x1b[H': 'home', '\x1b[F': 'end',
    '\x1b[3~': 'delete', '\x1b[5~': 'pageup', '\x1b[6~': 'pagedown', '\x1b[Z': 'tab',
  };
  function emitKeypressEvents(stream) {
    if (stream[keyReader]) return;
    stream[keyReader] = chunk => {
      for (const [sequence] of chunk.toString().matchAll(/\x1b\[[0-9;]*[~A-Za-z]|\x1b\w|[\s\S]/gu)) {
        const code = sequence.charCodeAt(0);
        const meta = sequence.startsWith('\x1b') && sequence.length === 2;
        const ctrl = code > 0 && code < 27 && !specialKeys[sequence];
        const name = specialKeys[sequence] ?? (ctrl ? String.fromCharCode(code + 96) : sequence.slice(meta ? 1 : 0).toLowerCase());
        const shift = /^[A-Z]$/.test(sequence) || sequence === '\x1b[Z';
        stream.emit('keypress', sequence.length === 1 || code !== 27 ? sequence : undefined, { sequence, name, ctrl, meta, shift });
      }
    };
    stream.on('data', stream[keyReader]);
  }
  function cursorTo(stream, x, y, cb) {
    if (typeof y === 'function') { cb = y; y = undefined; }
    return stream.write(y == null ? `\x1b[${x + 1}G` : `\x1b[${y + 1};${x + 1}H`, cb);
  }
  function moveCursor(stream, x, y, cb) {
    const horizontal = x ? `\x1b[${Math.abs(x)}${x < 0 ? 'D' : 'C'}` : '';
    const vertical = y ? `\x1b[${Math.abs(y)}${y < 0 ? 'A' : 'B'}` : '';
    return stream.write(horizontal + vertical, cb);
  }
  const clearLine = (stream, dir, cb) => stream.write(`\x1b[${dir < 0 ? 1 : dir > 0 ? 0 : 2}K`, cb);
  const clearScreenDown = (stream, cb) => stream.write('\x1b[0J', cb);
  class Interface extends EventEmitter {
    constructor(input, output, completer, terminal) {
      super();
      const opts = input.input ? input : { input, output, completer, terminal };
      this.input = opts.input;
      this.output = opts.output;
      this.terminal = opts.terminal ?? !!this.output?.isTTY;
      this._prompt = opts.prompt ?? '> ';
      this.line = '';
      this.cursor = 0;
      this._end = () => { if (this.line) this._submit(); this.close(); };
      this._data = (text, key) => this.write(text, key);
      if (this.terminal) {
        emitKeypressEvents(this.input);
        this.input.on('keypress', this._data);
        this.input.setRawMode?.(true);
      } else this.input.on('data', this._data);
      this.input.once('end', this._end);
      this.input.resume?.();
    }
    setPrompt(text) { this._prompt = text; }
    getPrompt() { return this._prompt; }
    prompt() { this.resume(); this.output?.write(this._prompt); }
    question(query, callback) { this.once('line', callback); this.resume(); this.output?.write(query); }
    pause() { this.input.pause?.(); this.emit('pause'); return this; }
    resume() { this.input.resume?.(); this.emit('resume'); return this; }
    _insert(text) {
      if (!text) return;
      this.line = this.line.slice(0, this.cursor) + text + this.line.slice(this.cursor);
      this.cursor += text.length;
    }
    _submit() {
      const line = this.line;
      this.line = '';
      this.cursor = 0;
      this.emit('line', line);
    }
    write(text, key) {
      if (this.closed) return;
      if (!key) {
        text = text.toString();
        if (this._cr && text.startsWith('\n')) text = text.slice(1);
        this._cr = text.endsWith('\r');
        let start = 0;
        for (const match of text.matchAll(/\r\n?|\n/g)) {
          this._insert(text.slice(start, match.index));
          this._submit();
          if (this.closed) return;
          start = match.index + match[0].length;
        }
        this._insert(text.slice(start));
        return;
      }
      const { name, ctrl } = key;
      if (name === 'return' || name === 'enter') { this.output?.write('\r\n'); this._submit(); return; }
      if (ctrl && name === 'c') { if (!this.emit('SIGINT')) this.close(); return; }
      if (ctrl && name === 'd' && !this.line) return this.close();
      if (name === 'left') this.cursor = Math.max(0, this.cursor - 1);
      else if (name === 'right') this.cursor = Math.min(this.line.length, this.cursor + 1);
      else if (name === 'home' || ctrl && name === 'a') this.cursor = 0;
      else if (name === 'end' || ctrl && name === 'e') this.cursor = this.line.length;
      else if (name === 'delete' || ctrl && name === 'd') this.line = this.line.slice(0, this.cursor) + this.line.slice(this.cursor + 1);
      else if (name === 'backspace' || ctrl && (name === 'h' || name === 'u')) {
        const start = ctrl && name === 'u' ? 0 : Math.max(0, this.cursor - 1);
        this.line = this.line.slice(0, start) + this.line.slice(this.cursor);
        this.cursor = start;
      } else if (text && !ctrl && name !== 'escape') this.write(text);
      if (this.output) {
        this.output.write('\r\x1b[0K' + this._prompt + this.line);
        if (this.cursor < this.line.length) moveCursor(this.output, this.cursor - this.line.length, 0);
      }
    }
    close() {
      if (this.closed) return;
      this.closed = true;
      this.input.off(this.terminal ? 'keypress' : 'data', this._data).off('end', this._end);
      if (this.terminal) this.input.setRawMode?.(false);
      this.input.pause?.();
      this.emit('close');
    }
    async *[Symbol.asyncIterator]() {
      const lines = [];
      let wake;
      const line = value => { lines.push(value); wake?.(); };
      const close = () => wake?.();
      this.on('line', line).on('close', close);
      try {
        while (!this.closed || lines.length) {
          if (lines.length) yield lines.shift();
          else await new Promise(resolve => { wake = resolve; });
        }
      } finally { this.off('line', line).off('close', close); this.close(); }
    }
  }
  modules.readline = {
    Interface, createInterface: (...args) => new Interface(...args), emitKeypressEvents,
    cursorTo, moveCursor, clearLine, clearScreenDown,
  };

  function command(file, args, options) {
    if (!Array.isArray(args)) { options = args ?? options; args = []; }
    if (typeof options === 'string') options = { encoding: options };
    options ??= {};
    if (typeof file !== 'string' || !file) throw new TypeError('Expected executable path');
    args = args.map(String);
    if (options.shell) {
      const text = [file, ...args].join(' ');
      const windows = process.platform === 'win32';
      file = typeof options.shell === 'string' ? options.shell : windows ? process.env.ComSpec || 'cmd.exe' : '/bin/sh';
      args = windows && /cmd(?:\.exe)?$/i.test(file) ? ['/d', '/s', '/c', text] : ['-c', text];
    }
    const stdio = [0, 1, 2].map(i => {
      const mode = Array.isArray(options.stdio) ? options.stdio[i] : options.stdio;
      if (mode == null || mode === -1 || mode === 'overlapped') return 'pipe';
      if (mode === i || mode.fd === i) return 'inherit';
      if (mode === 'inherit' || mode === 'ignore' || mode === 'pipe') return mode;
      throw new TypeError(`Unsupported stdio: ${mode}`);
    });
    let env = process.env;
    if (options.env) {
      env = Object.create(null);
      for (const key in options.env) if (options.env[key] !== undefined) env[key] = String(options.env[key]);
    }
    const cwd = options.cwd?.href ? modules.url.fileURLToPath(options.cwd) : options.cwd;
    return { spec: { file, args, cwd, env, stdio, detached: !!options.detached }, options };
  }

  function encodeInput(data, encoding) {
    if (Buffer.isBuffer(data)) return data.toString('base64');
    return Buffer.from(data, typeof data === 'string' && encoding !== 'buffer' ? encoding : undefined).toString('base64');
  }
  function collect(chunks, encoding) {
    if (!chunks) return null;
    const buffer = chunks.length === 1 ? chunks[0] : Buffer.concat(chunks);
    return !encoding || encoding === 'buffer' ? buffer : buffer.toString(encoding);
  }
  function spawnSync(file, args, opts) {
    const { spec, options } = command(file, args, opts);
    const result = { status: null, signal: null, pid: 0, output: null, stdout: null, stderr: null };
    const input = options.input == null ? undefined : encodeInput(options.input, options.encoding);
    try { result.pid = native('spawn', spec); }
    catch (error) { result.error = error; return result; }
    const { pid } = result;
    if (spec.stdio[0] === 'pipe') {
      if (input) native('write', [pid, input]);
      native('write', [pid, null]);
    }
    const chunks = spec.stdio.map((mode, i) => mode === 'pipe' && i ? [] : null);
    const count = [0, 0, 0];
    const deadline = options.timeout > 0 ? Date.now() + options.timeout : Infinity;
    function stop(code) {
      result.error = Object.assign(new Error(`spawnSync ${file} ${code}`), { code, path: file });
      native('kill', [pid, options.killSignal ?? 'SIGTERM']);
    }
    for (;;) {
      const event = native('poll', [pid, deadline === Infinity || result.error ? null : 5]);
      if (event) {
        const [fd, data, signal] = event;
        if (fd === 0) { result.status = data; result.signal = signal; break; }
        if (data && !result.error) {
          const bytes = Buffer.from(data, 'base64');
          chunks[fd].push(bytes);
          count[fd] += bytes.length;
          if (count[fd] > (options.maxBuffer ?? 1024 * 1024)) stop('ENOBUFS');
        }
      }
      if (!result.error && deadline !== Infinity && Date.now() >= deadline) stop('ETIMEDOUT');
    }
    result.stdout = collect(chunks[1], options.encoding);
    result.stderr = collect(chunks[2], options.encoding);
    result.output = [null, result.stdout, result.stderr];
    return result;
  }
  function execFileSync(file, args, options) {
    if (!Array.isArray(args)) { options = args ?? options; args = []; }
    const result = spawnSync(file, args, options);
    if (result.stderr?.length && !options?.stdio) stderr.write(result.stderr);
    if (result.error || result.status !== 0) {
      const error = result.error ?? new Error(`Command failed: ${file} ${args.join(' ')}\n${result.stderr ?? ''}`);
      throw Object.assign(error, result);
    }
    return result.stdout;
  }
  function shellOptions(options) {
    if (typeof options === 'string') options = { encoding: options };
    return { ...options, shell: options?.shell || true };
  }
  function execSync(text, options) { return execFileSync(text, [], shellOptions(options)); }

  class ChildInput extends EventEmitter {
    constructor(pid) { super(); this.pid = pid; }
    write(chunk, encoding, cb) {
      if (typeof encoding === 'function') { cb = encoding; encoding = undefined; }
      if (this.writableEnded) throw new Error('write after end');
      native('write', [this.pid, encodeInput(chunk, encoding)]);
      cb?.();
      return true;
    }
    end(chunk, encoding, cb) {
      if (typeof chunk === 'function') { cb = chunk; chunk = undefined; }
      if (typeof encoding === 'function') { cb = encoding; encoding = undefined; }
      if (chunk != null) this.write(chunk, encoding);
      if (!this.writableEnded) {
        native('write', [this.pid, null]);
        this.writableEnded = true;
        this.emit('finish');
      }
      cb?.();
      return this;
    }
  }
  class ChildProcess extends EventEmitter {
    constructor(spec, options) {
      super();
      this.spawnfile = spec.file;
      this.spawnargs = [spec.file, ...spec.args];
      this.exitCode = this.signalCode = null;
      this.killed = false;
      try { this.pid = native('spawn', spec); }
      catch (error) {
        setTimeout(() => { this.emit('error', error); this.emit('close', null, null); }, 0);
        return;
      }
      this.stdio = spec.stdio.map((mode, i) => mode === 'pipe' ? (i ? new Readable() : new ChildInput(this.pid)) : null);
      [this.stdin, this.stdout, this.stderr] = this.stdio;
      const abort = () => this.kill(options.killSignal);
      if (options.signal?.aborted) abort();
      else options.signal?.addEventListener('abort', abort, { once: true });
      const deadline = options.timeout > 0 ? Date.now() + options.timeout : Infinity;
      let started = false;
      this.timer = setInterval(() => {
        if (!started) { started = true; this.emit('spawn'); }
        if (!this.killed && deadline !== Infinity && Date.now() >= deadline) abort();
        // Bound work per tick so a noisy child cannot starve other timers.
        for (let i = 0; i < 16; i++) {
          const event = native('poll', [this.pid, 0]);
          if (!event) break;
          const [fd, data, signal] = event;
          if (fd) { this.stdio[fd]._receive(data); continue; }
          clearInterval(this.timer);
          options.signal?.removeEventListener('abort', abort);
          this.exitCode = data;
          this.signalCode = signal;
          this.emit('exit', data, signal);
          this.emit('close', data, signal);
          return;
        }
      }, 5);
    }
    kill(signal = 'SIGTERM') {
      if (!this.pid || this.exitCode !== null || this.signalCode !== null) return false;
      this.killed = native('kill', [this.pid, signal]);
      return this.killed;
    }
    ref() { this.timer?.ref(); return this; }
    unref() { this.timer?.unref(); return this; }
  }
  function spawn(file, args, opts) {
    const { spec, options } = command(file, args, opts);
    return new ChildProcess(spec, options);
  }
  function execFile(file, args, options, callback) {
    if (typeof args === 'function') { callback = args; args = []; }
    if (typeof options === 'function') { callback = options; options = undefined; }
    if (!Array.isArray(args)) { options = args ?? options; args = []; }
    if (typeof options === 'string') options = { encoding: options };
    const child = spawn(file, args, options);
    const chunks = [null, [], []];
    let error = null;
    for (const fd of [1, 2]) {
      let size = 0;
      child.stdio?.[fd]?.on('data', bytes => {
        if (error) return;
        size += bytes.length;
        if (size > (options?.maxBuffer ?? 1024 * 1024)) {
          error = new RangeError('Child output exceeded maxBuffer');
          child.kill(options?.killSignal);
        } else chunks[fd].push(bytes);
      });
    }
    child.once('error', e => { error = e; });
    child.once('close', (code, signal) => {
      if (!callback) return;
      const encoding = options?.encoding ?? 'utf8';
      const out = collect(chunks[1], encoding), err = collect(chunks[2], encoding);
      if (code !== 0 && !error) error = Object.assign(new Error(`Command failed: ${file}\n${err}`), { code, signal, killed: child.killed });
      callback(error, out, err);
    });
    return child;
  }
  function exec(text, options, callback) {
    if (typeof options === 'function') { callback = options; options = undefined; }
    return execFile(text, [], shellOptions(options), callback);
  }
  for (const fn of [exec, execFile]) {
    fn[promisify.custom] = (...args) => {
      let child;
      const promise = new Promise((resolve, reject) => {
        child = fn(...args, (error, stdout, stderr) => {
          if (error) reject(Object.assign(error, { stdout, stderr }));
          else resolve({ stdout, stderr });
        });
      });
      promise.child = child;
      return promise;
    };
  }
  modules.child_process = { ChildProcess, spawnSync, spawn, execFileSync, execSync, execFile, exec };
})();
