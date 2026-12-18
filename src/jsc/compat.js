(() => {
  const builtin = globalThis.__tbBuiltins, host = globalThis.__tbHost;
  const {EventEmitter} = builtin.events;
  function call(op, data = '') {
    const result = host(op, data);
    if (typeof result === 'string' && result[0] === '!') throw new Error(result.slice(1));
    return result;
  }
  class AssertionError extends Error {
    constructor({message,actual,expected,operator}) {
      super(message ?? `Assertion failed: ${actual} ${operator} ${expected}`);
      Object.assign(this, {actual,expected,operator,name:'AssertionError',code:'ERR_ASSERTION'});
    }
  }
  function check(actual,expected,message,operator) {
    if (message instanceof Error) throw message;
    throw new AssertionError({actual,expected,message,operator});
  }
  function ok(actual,message) { if (!actual) check(actual,true,message,'=='); }
  builtin.assert = Object.assign(ok, {ok, AssertionError,
    fail(message) { check(undefined,undefined,message ?? 'Failed','fail'); },
    equal(a,b,message) { if (a != b) check(a,b,message,'=='); },
    strictEqual(a,b,message) { if (!Object.is(a,b)) check(a,b,message,'==='); },
    deepStrictEqual(a,b,message) { if (!builtin.util.isDeepStrictEqual(a,b)) check(a,b,message,'deepStrictEqual'); }
  });
  builtin.v8 = { getHeapStatistics() {
    const [total_heap_size, used_heap_size, external_memory] = JSON.parse(call('heap'));
    return {total_heap_size, used_heap_size, external_memory};
  }};
  const zipped = (op, data) => Buffer.from(call(op, Buffer.from(data).toString('base64')) ?? '', 'base64');
  builtin.zlib = {gzipSync: data=>zipped('gzip',data),gunzipSync: data=>zipped('gunzip',data)};
  builtin.querystring = {
    parse(text) {
      const obj = Object.create(null);
      for (const [name,value] of new URLSearchParams(text)) obj[name] = name in obj ? [].concat(obj[name],value) : value;
      return obj;
    },
    stringify(obj) { return Object.entries(obj).flatMap(([name,values])=>[].concat(values).map(value=>encodeURIComponent(name)+'='+encodeURIComponent(value??''))).join('&'); },
    escape:encodeURIComponent, unescape:decodeURIComponent
  };
  class StringDecoder {
    constructor(encoding='utf8') {this.encoding=encoding;this.pending=Buffer.alloc(0);}
    write(chunk) {
      const bytes = Buffer.concat([this.pending,Buffer.from(chunk)]);
      let len=bytes.length;
      if (/^utf-?8$/i.test(this.encoding) && len) {
        let i=len-1;
        while(i>0 && (bytes[i]&192)===128) i--;
        const width = bytes[i]>=240 ? 4 : bytes[i]>=224 ? 3 : bytes[i]>=192 ? 2 : 1;
        if(i+width>len) len=i;
      }
      this.pending=bytes.subarray(len);
      return bytes.subarray(0,len).toString(this.encoding);
    }
    end(chunk) {
      const text=(chunk ? this.write(chunk) : '')+this.pending.toString(this.encoding);
      this.pending=Buffer.alloc(0);
      return text;
    }
  }
  builtin.string_decoder={StringDecoder};
  class PassThrough extends EventEmitter {
    #queue = [];
    #done = false;
    #wake;
    setEncoding(encoding) {this.encoding=encoding;return this;}
    write(chunk) {
      if(this.#done) throw Error('write after end');
      const data = this.encoding ? Buffer.from(chunk).toString(this.encoding) : Buffer.from(chunk);
      if (!this.emit('data',data)) this.#queue.push(data);
      this.#wake?.(); return true;
    }
    end(chunk) {
      if(chunk != null) this.write(chunk);
      this.#done = true; this.#wake?.(); this.emit('end'); this.emit('finish');
    }
    async *[Symbol.asyncIterator]() {
      while (this.#queue.length || !this.#done) {
        if(this.#queue.length) yield this.#queue.shift();
        else await new Promise(resolve => this.#wake=resolve);
      }
    }
    pipe(dest,options) {pipeline(this,dest,options).catch(e=>dest.emit('error',e));return dest;}
  }
  async function pipeline(source,dest,options) {
    for await(const chunk of source) dest.write(chunk);
    if(options?.end !== false) dest.end();
  }
  builtin.stream.PassThrough = PassThrough;
  builtin['stream/promises']={pipeline};
  builtin.http2 = { constants: { HTTP2_HEADER_METHOD: ':method', HTTP2_HEADER_PATH: ':path',
    HTTP2_HEADER_STATUS: ':status', HTTP2_HEADER_SCHEME: ':scheme', HTTP2_HEADER_AUTHORITY: ':authority' },
    createSecureServer() { throw Error('TinyBun does not support HTTP/2 servers'); } };
  builtin.tls = {
    TLSSocket: class TLSSocket extends builtin.stream.Duplex {
      constructor() { super(); throw Error('TinyBun does not support raw TLS sockets'); }
    },
  };
  const STATUS_CODES={200:'OK',201:'Created',204:'No Content',301:'Moved Permanently',302:'Found',304:'Not Modified',400:'Bad Request',401:'Unauthorized',403:'Forbidden',404:'Not Found',405:'Method Not Allowed',413:'Payload Too Large',426:'Upgrade Required',500:'Internal Server Error',502:'Bad Gateway',503:'Service Unavailable'};
  class Socket extends EventEmitter {
    constructor(id) {
      super();
      this.id=id;
      this.readable=this.writable=true;
      this._readableState={length:0,endEmitted:false};
      this._writableState={length:0,finished:false};
      this.resume();
    }
    io(action, data='') { return call('socket',JSON.stringify([action,this.id,data])); }
    setNoDelay(on=true) {this.io('nodelay',on?'1':'0');return this;}
    pause() {clearInterval(this.timer);this.timer=null;return this;}
    resume() {
      this.timer ??= setInterval(()=>{
        let data;
        try {data=this.io('read');} catch (e) {this.destroy(e);return;}
        if (data==='end') {
          this._readableState.endEmitted=true;
          this.emit('end');this.destroy();
        } else if (data) this.emit('data',Buffer.from(data,'base64'));
      },10);
      return this;
    }
    unshift(bytes) {process.nextTick(()=>this.emit('data',bytes));}
    cork() {this.buffer ??=[];}
    uncork() {
      const chunks=this.buffer;
      if (!chunks) return;
      this.buffer=null;
      this._writableState.length=0;
      this.write(Buffer.concat(chunks));
    }
    write(data, cb) {
      const bytes=Buffer.isBuffer(data)?data:Buffer.from(data);
      if (this.buffer) {this.buffer.push(bytes);this._writableState.length+=bytes.length;}
      else this.io('write',bytes.toString('base64'));
      if (cb) process.nextTick(cb);
      return true;
    }
    end(data) {
      if (this.destroyed) return;
      if (data) this.write(data);
      this.uncork();
      this._writableState.finished=true;
      this.emit('finish');
      this.destroy();
    }
    destroy(error) {
      if (this.destroyed) return;
      this.destroyed=true;
      this.writable=this.readable=false;
      this.pause();
      this.io('close');
      if (error) this.emit('error',error);
      this.emit('close');
    }
  }
  function incoming(request) {
    const url = new URL(request.url);
    return Object.assign(new PassThrough(),{url:url.pathname+url.search,method:request.method,headers:Object.fromEntries(request.headers),httpVersion:'1.1',httpVersionMajor:1});
  }
  class Server extends EventEmitter {
    constructor(options, listener) {
      super();
      if(typeof options==='function') listener=options;
      if(listener) this.on('request',listener);
      this.listening=false;
    }
    listen(port,hostname,callback) {
      if(typeof hostname==='function') {callback=hostname;hostname=undefined;}
      if(typeof port==='object') {hostname=port.host;port=port.port;}
      if(callback) this.once('listening', callback);
      try {
        this.handle=Bun.serve({port,hostname,upgrade:(request,id,head)=>{
          const socket=new Socket(id), req=incoming(request);
          req.socket=req.connection=socket;
          try {
            if (!this.emit('upgrade',req,socket,head) || !socket.listenerCount('data')) socket.destroy();
          } catch(e) {socket.destroy();throw e;}
        },fetch: async request=>{
          const req=incoming(request);
          const body=await request.text();
          return new Promise((resolve,reject)=>{
            const headers = new Headers(), chunks=[];
            const res=Object.assign(new EventEmitter(),{
              statusCode:200,headersSent:false,writableEnded:false,
              appendHeader(k,v){headers.append(k,v);return this;},
              setHeader(k,v){headers.set(k,v);return this;},getHeader(k){return headers.get(k)??undefined;},
              getHeaders(){return Object.fromEntries(headers);},removeHeader(k){headers.delete(k);},hasHeader(k){return headers.has(k);},
              writeHead(code,reason,values){this.statusCode=code;for(const [k,v] of Object.entries(values??reason??{})) headers.set(k,v);this.headersSent=true;return this;},
              write(chunk){this.headersSent=true;chunks.push(Buffer.from(chunk));return true;},
              end(chunk){if(chunk!=null)this.write(chunk);this.writableEnded=this.headersSent=true;resolve(new Response(chunks.length === 1 ? chunks[0] : Buffer.concat(chunks), {status:this.statusCode,headers}));this.emit('finish');return this;}
            });
            res.on('error',reject);
            this.emit('request',req,res);
            req.end(body || undefined);
          });
        }});
        this.listening=true; process.nextTick(()=>this.emit('listening'));
      } catch(error) {process.nextTick(()=>this.emit('error',error));}
      return this;
    }
    address(){return this.listening? {address:this.handle.hostname,port:this.handle.port,family:this.handle.hostname.includes(':')?'IPv6':'IPv4'}:null;}
    close(callback){this.handle?.stop();this.listening=false;process.nextTick(()=>{this.emit('close');callback?.();});return this;}
  }
  function get(url,options,callback) {
    if(typeof options==='function'){callback=options;options={};}
    const request=new EventEmitter();
    if(callback) request.once('response',callback);
    const id=call('httpGet',JSON.stringify([String(url), options?.headers?.Accept??options?.headers?.accept??'*/*']));
    const timer=setInterval(()=>{
      let result;
      try {result=call('httpPoll',id);} catch(error){clearInterval(timer);request.emit('error',error);return;}
      if(result==='pending') return;
      clearInterval(timer);
      const response = new PassThrough();
      response.statusCode=200;
      request.emit('response',response);
      response.end(Buffer.from(result.slice(5),'base64'));
    },2);
    return request;
  }
  builtin.http={STATUS_CODES, Server, createServer:(...args)=>new Server(...args), get};
  builtin.https={get,createServer(){throw Error('TinyBun does not support server-side TLS');}};
})();
