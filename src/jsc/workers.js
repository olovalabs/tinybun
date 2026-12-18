(() => {
  const host = globalThis.__tbHost;
  const modules = globalThis.__tbBuiltins;
  const EventEmitter = modules.events.EventEmitter;
  function call(command, id = 0, data = '') {
    const result = host('worker', JSON.stringify([command, id, data]));
    if (result.startsWith('!')) throw new Error(result.slice(1));
    return result;
  }
  const [threadId, initial] = JSON.parse(call('init'));
  function encode(value, transferList) {
    if (transferList?.length) throw new Error('Transferring objects between workers is unsupported');
    return JSON.stringify([value], (_, v) => {
      if (typeof v === 'function' || typeof v === 'symbol' || typeof v === 'bigint' || v instanceof MessagePort ||
          v instanceof ArrayBuffer || ArrayBuffer.isView(v) || (typeof SharedArrayBuffer !== 'undefined' && v instanceof SharedArrayBuffer)) {
        throw new TypeError('TinyBun worker messages require JSON data');
      }
      return v;
    });
  }
  class MessagePort extends EventEmitter {
    constructor() {
      super();
      this.queue = [];
      this.closed = false;
      this.on('newListener', name => { if (name === 'message') this.start(); });
    }
    start() {
      if (!this.closed && this.queue.length && !this.timer) this.timer = setTimeout(() => {
        this.timer = null;
        while (this.queue.length && this.listenerCount('message')) this.emit('message', this.queue.shift());
      }, 0);
      if (this.id === undefined || this.closed || this.timer) return;
      this.timer = setInterval(() => {
        const result = call('poll', this.id);
        if (result === 'pending') return;
        if (result.startsWith('exit:')) {
          this.close();
          this.threadId = -1;
          this.emit('exit', Number(result.slice(5)));
        } else if (result.startsWith('error:')) this.emit('error', new Error(result.slice(6)));
        else this.emit('message', JSON.parse(result.slice(8))[0]);
        if (this.id === 0 && !this.listenerCount('message')) {
          clearInterval(this.timer);
          this.timer = null;
        }
      }, 2);
    }
    postMessage(value, transferList) {
      if (this.closed) return;
      const data = encode(value, transferList);
      if (this.id !== undefined) call('send', this.id, data);
      else if (!this.peer.closed) {
        this.peer.queue.push(JSON.parse(data)[0]);
        if (this.peer.listenerCount('message')) this.peer.start();
      }
    }
    close() { if (!this.closed) { this.closed = true; clearInterval(this.timer); this.emit('close'); } }
    ref() { this.timer?.ref(); return this; }
    unref() { this.timer?.unref(); return this; }
    hasRef() { return this.timer?.hasRef() ?? false; }
  }
  class MessageChannel {
    constructor() {
      this.port1 = new MessagePort(); this.port2 = new MessagePort();
      this.port1.peer = this.port2; this.port2.peer = this.port1;
    }
  }
  function receiveMessageOnPort(port) {
    if (!(port instanceof MessagePort)) throw new TypeError('Expected a MessagePort');
    if (port.id !== undefined) throw new Error('Synchronous worker reads are unsupported');
    return port.queue.length ? { message:port.queue.shift() } : undefined;
  }
  class Worker extends MessagePort {
    constructor(filename, options = {}) {
      super();
      const data = encode(options.workerData, options.transferList);
      const source = options.eval ? filename : filename instanceof URL ? modules.url.fileURLToPath(filename) : modules.path.resolve(filename);
      this.id = this.threadId = Number(call('start', 0, JSON.stringify([source, !!options.eval, data])));
      this.start();
      process.nextTick(() => this.emit('online'));
    }
    terminate() {
      if (this.closed) return Promise.resolve();
      this.ref(); call('stop', this.id);
      return new Promise(resolve => this.once('exit', resolve));
    }
  }
  const parentPort = threadId ? new MessagePort() : null;
  if (parentPort) parentPort.id = 0;
  modules.worker_threads = {Worker, MessageChannel, MessagePort, parentPort, threadId, isMainThread: !threadId,
    workerData: initial ? JSON.parse(initial)[0] : null, receiveMessageOnPort};
})();
