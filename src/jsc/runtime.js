(() => {
  const host = globalThis.__tbHost;
  delete globalThis.__tbHost;
  globalThis.__tbPollAddons = () => host('pollAddons', '');
  const timers = new Map();
  let id = 0;
  function schedule() {
    let due = Infinity;
    for (const timer of timers.values()) due = Math.min(due, timer.due);
    const referenced = [...timers.values()].some(t => t.referenced);
    host(referenced ? 'wake' : 'idle', due === Infinity ? '' : String(Math.max(0, due - Date.now())));
  }
  function timer(repeat, callback, ms, args) {
    if (typeof callback !== 'function') throw new TypeError('Expected timer callback');
    const delay = Math.max(1, Number(ms) | 0);
    const key = ++id;
    const t = { repeat, callback, args, delay, due: Date.now() + delay, referenced: true };
    timers.set(key, t);
    schedule();
    return {
      [Symbol.toPrimitive]() { return key; },
      ref() { t.referenced = true; schedule(); return this; },
      unref() { t.referenced = false; schedule(); return this; },
      hasRef() { return t.referenced; }
    };
  }
  globalThis.setTimeout = (fn, ms, ...args) => timer(false, fn, ms, args);
  globalThis.setInterval = (fn, ms, ...args) => timer(true, fn, ms, args);
  globalThis.clearTimeout = globalThis.clearInterval = key => { timers.delete(Number(key)); schedule(); };
  globalThis.setImmediate = (fn, ...args) => setTimeout(fn, 0, ...args);
  globalThis.clearImmediate = clearTimeout;
  class Event {
    constructor(type, options = {}) {
      this.type = String(type);
      this.cancelable = !!options.cancelable;
      this.defaultPrevented = false;
      this.timeStamp = performance.now();
    }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
    stopImmediatePropagation() { this.stopped = true; }
  }
  class CustomEvent extends Event {
    constructor(type, options = {}) { super(type,options); this.detail = options.detail ?? null; }
  }
  class EventTarget {
    #events = new Map();
    addEventListener(type, fn, options = {}) {
      if (!fn || options?.signal?.aborted) return;
      const listeners = this.#events.get(type) ?? new Map();
      if (!listeners.has(fn)) listeners.set(fn, !!options?.once);
      this.#events.set(type, listeners);
      options?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), {once:true});
    }
    removeEventListener(type, fn) { this.#events.get(type)?.delete(fn); }
    dispatchEvent(event) {
      event.target = event.currentTarget = this;
      const listeners = this.#events.get(event.type);
      for (const [fn, once] of [...(listeners ?? [])]) {
        if (!listeners.has(fn)) continue;
        if (once) listeners.delete(fn);
        if (typeof fn === 'function') fn.call(this, event);
        else fn.handleEvent(event);
        if (event.stopped) break;
      }
      event.currentTarget = null;
      return !event.defaultPrevented;
    }
  }
  class AbortSignal extends EventTarget {
    aborted = false;
    throwIfAborted() { if (this.aborted) throw this.reason; }
    static abort(reason) { const c = new AbortController(); c.abort(reason); return c.signal; }
    static timeout(ms) {
      const c = new AbortController();
      setTimeout(() => c.abort(Object.assign(Error('Timed out'), {name:'TimeoutError'})), ms).unref();
      return c.signal;
    }
  }
  class AbortController {
    signal = new AbortSignal();
    abort(reason = Object.assign(Error('Aborted'), {name:'AbortError'})) {
      if (this.signal.aborted) return;
      Object.assign(this.signal, {aborted:true, reason});
      const event = new Event('abort');
      this.signal.dispatchEvent(event);
      this.signal.onabort?.(event);
    }
  }
  Object.assign(globalThis, {Event, CustomEvent, EventTarget, AbortController, AbortSignal});
  globalThis.__tbTick = () => {
    const now = Date.now();
    for (const [key, t] of timers) {
      if (t.due > now) continue;
      if (t.repeat) t.due = now + t.delay;
      else timers.delete(key);
      t.callback(...t.args);
    }
    schedule();
  };
  class Headers {
    #values = new Map();
    constructor(input = {}) {
      for (const [name, value] of input[Symbol.iterator] ? input : Object.entries(input)) this.append(name, value);
    }
    get(name) { return this.#values.get(String(name).toLowerCase()) ?? null; }
    has(name) { return this.get(name) !== null; }
    set(name, value) {
      if (!/^[\w-]+$/.test(name) || /[\r\n\0]/.test(value)) throw new TypeError('Invalid header');
      this.#values.set(String(name).toLowerCase(), String(value));
    }
    append(name, value) { this.set(name, this.has(name) ? this.get(name) + ', ' + value : value); }
    delete(name) { this.#values.delete(String(name).toLowerCase()); }
    [Symbol.iterator]() { return this.#values.entries(); }
  }
  class Body {
    constructor(body, options) {
      this.headers = new Headers(options.headers);
      if (ArrayBuffer.isView(body) || body instanceof ArrayBuffer) this._bytes = Buffer.from(body);
      else this._text = body == null ? '' : String(body);
    }
    async text() { return this._text ?? this._bytes.toString(); }
    async json() { return JSON.parse(await this.text()); }
  }
  class Request extends Body {
    constructor(url, options = {}) {
      super(options.body, options);
      this.url = String(url);
      this.method = options.method ?? 'GET';
    }
  }
  class Response extends Body {
    constructor(body, options = {}) {
      super(body, options);
      this.status = Number(options.status ?? 200);
      if (!Number.isInteger(this.status) || this.status < 200 || this.status > 599) throw new RangeError('Invalid HTTP status');
      if (body != null && !this.headers.has('content-type')) this.headers.set('content-type', 'text/plain;charset=UTF-8');
      this.ok = this.status >= 200 && this.status < 300;
    }
    static json(value, options = {}) {
      const headers = new Headers(options.headers);
      if (!headers.has('content-type')) headers.set('content-type', 'application/json');
      return new Response(JSON.stringify(value), { ...options, headers });
    }
    static redirect(url, status = 302) { return new Response(null, { status, headers: { location: url } }); }
  }
  Object.assign(globalThis, { Headers, Request, Response });
  function serve(options) {
    if (options.tls || options.websocket || options.unix) throw new Error('Only plain HTTP is supported');
    if (typeof options.fetch !== 'function' && !options.routes) throw new TypeError('Expected fetch or routes');
    const hostname = String(options.hostname ?? '127.0.0.1');
    const address = hostname.includes(':') && !hostname.startsWith('[') ? `[${hostname}]` : hostname;
    const port = host('listen', `${address}:${options.port ?? 3000}`);
    if (!/^\d+$/.test(port)) throw new Error(port);
    let stopped = false;
    const server = { hostname, port: Number(port), url: `http://${address}:${port}/`,
      stop() { if (!stopped) host('stop', ''); stopped = true; }
    };
    globalThis.__tbDispatch = async data => {
      try {
        const [method, url, headers, body, socket, head] = JSON.parse(data);
        const req = new Request(url, { method, headers, body });
        if (socket != null) {
          if (options.upgrade) options.upgrade(req, socket, Buffer.from(head,'base64'));
          else host('socket', JSON.stringify(['close',socket,'']));
          return;
        }
        const path = url.slice(url.indexOf('/', 7)).split('?')[0];
        const route = options.routes?.[path];
        const handler = route instanceof Response || typeof route === 'function' ? route : route?.[method];
        const response = handler instanceof Response ? handler : handler ? await handler(req, server)
          : options.fetch ? await options.fetch(req, server) : new Response('Not Found', { status: 404 });
        if (!(response instanceof Response)) throw new TypeError('Expected a Response');
        const payload = response._bytes ? {base64:response._bytes.toString('base64')} : response._text;
        host('reply', JSON.stringify([response.status, [...response.headers], payload]));
      } catch (error) {
        host('reply', '[500,[],"Internal Server Error"]');
        console.error(error);
      }
    };
    return server;
  }
  globalThis.Bun = { serve, argv: process.argv, sleep: ms => new Promise(resolve => setTimeout(resolve, ms)) };
})();
