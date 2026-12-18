use super::{Api, Context, ENGINE, Ref};
use crate::{Result, fail};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    cell::RefCell,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};

#[derive(Default)]
struct State {
    listener: Option<TcpListener>,
    response: Option<String>,
    wake: Option<Instant>,
    idle: bool,
    addons: bool,
    sockets: std::collections::HashMap<u32, TcpStream>,
    next_socket: u32,
}
thread_local! { static STATE: RefCell<State> = RefCell::default(); }

impl State {
    fn call(&mut self, op: &str, data: &str) -> Result<String> {
        match op {
            "listen" => {
                if self.listener.is_some() {
                    return Err(fail("only one HTTP listener per script is supported"));
                }
                let listener = TcpListener::bind(data)?;
                let port = listener.local_addr()?.port();
                self.listener = Some(listener);
                return Ok(port.to_string());
            }
            "stop" => self.listener = None,
            "socket" => {
                let (action, id, payload): (&str, u32, &str) = serde_json::from_str(data)?;
                if action == "close" {
                    self.sockets.remove(&id);
                    return Ok(String::new());
                }
                let stream = self
                    .sockets
                    .get_mut(&id)
                    .ok_or_else(|| fail("socket closed"))?;
                match action {
                    "write" => {
                        let bytes = STANDARD.decode(payload)?;
                        stream.set_nonblocking(false)?;
                        let result = stream.write_all(&bytes);
                        stream.set_nonblocking(true)?;
                        result?;
                    }
                    "read" => {
                        let mut bytes = [0; 16384];
                        return match stream.read(&mut bytes) {
                            Ok(0) => Ok("end".into()),
                            Ok(n) => Ok(STANDARD.encode(&bytes[..n])),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                Ok(String::new())
                            }
                            Err(e) => Err(e.into()),
                        };
                    }
                    "nodelay" => stream.set_nodelay(payload == "1")?,
                    _ => return Err(fail("invalid socket operation")),
                }
            }
            "reply" => self.response = Some(data.to_owned()),
            "wake" | "idle" => {
                self.idle = op == "idle";
                self.wake = if data.is_empty() {
                    None
                } else {
                    Some(Instant::now() + Duration::from_millis(data.parse::<u32>()?.into()))
                }
            }
            _ => return Err(fail("unknown runtime operation")),
        }
        Ok(String::new())
    }
}

unsafe fn string_value(api: &Api, ctx: Ref, value: &str) -> Ref {
    let s = api.string(value);
    // SAFETY: the active context retains its own reference to the string.
    unsafe {
        let result = (api.JSValueMakeString)(ctx, s);
        (api.JSStringRelease)(s);
        result
    }
}

pub(super) unsafe extern "C" fn host(
    ctx: Ref,
    _: Ref,
    _: Ref,
    count: usize,
    args: *const Ref,
    exception: *mut Ref,
) -> Ref {
    let api = ENGINE.get().unwrap().as_ref().unwrap();
    // SAFETY: JSC supplies the two live argument references for this callback.
    unsafe {
        if count != 2 {
            return (api.JSValueMakeUndefined)(ctx);
        }
        let Some(op) = api.text(ctx, *args, exception) else {
            return (api.JSValueMakeUndefined)(ctx);
        };
        let Some(data) = api.text(ctx, *args.add(1), exception) else {
            return (api.JSValueMakeUndefined)(ctx);
        };
        let op = String::from_utf8_lossy(&op);
        let data = String::from_utf8_lossy(&data);
        let result = match op.as_ref() {
            "node" => super::node::call(&data),
            "extra" => super::node_extra::call(&data),
            "resolve" => super::modules::require(&data),
            "worker" => super::workers::call(&data),
            "equal" => super::modules::system(&op, &data),
            "addon" => {
                type Load = unsafe extern "C" fn(Ref, *const std::ffi::c_char, *mut Ref) -> Ref;
                match (
                    api._library.get::<Load>(b"TBLoadAddon"),
                    std::ffi::CString::new(data.as_ref()),
                ) {
                    (Ok(load), Ok(path)) => {
                        STATE.with_borrow_mut(|s| s.addons = true);
                        return load(ctx, path.as_ptr(), exception);
                    }
                    (Err(_), _) => Err(fail("This JavaScriptCore build lacks the Node-API bridge")),
                    (_, Err(e)) => Err(fail(e.to_string())),
                }
            }
            "pollAddons" => {
                match api
                    ._library
                    .get::<unsafe extern "C" fn() -> i32>(b"TBPollAddons")
                {
                    Ok(poll) => {
                        let state = poll();
                        STATE.with_borrow_mut(|s| {
                            s.addons = state != 0;
                        });
                        Ok(String::new())
                    }
                    Err(e) => Err(fail(e.to_string())),
                }
            }
            "heap" => {
                // The bridge writes capacity, used bytes and external bytes under the VM lock.
                match api
                    ._library
                    .get::<unsafe extern "C" fn(Ref, *mut usize)>(b"TBHeapStats")
                {
                    Ok(stats) => {
                        let mut sizes = [0; 3];
                        stats(ctx, sizes.as_mut_ptr());
                        Ok(format!("{sizes:?}"))
                    }
                    Err(e) => Err(fail(e.to_string())),
                }
            }
            "httpGet" | "httpPoll" | "gzip" | "gunzip" => super::modules::transport(&op, &data),
            "release" | "hostname" | "ip" | "lookup" | "random" | "hash" | "parallelism"
            | "home" | "tmp" => super::modules::system(&op, &data),
            _ => STATE.with_borrow_mut(|s| s.call(&op, &data)),
        };
        match result {
            Ok(value) if !value.is_empty() => string_value(api, ctx, &value),
            Err(e) => string_value(api, ctx, &format!("!{e}")),
            _ => (api.JSValueMakeUndefined)(ctx),
        }
    }
}

fn tick(context: &Context, deadline: Instant) -> Result<()> {
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    STATE.with_borrow_mut(|s| s.wake = None);
    context.evaluate("__tbTick()", "tb:timer")
}

fn drain_tasks(context: &Context) -> bool {
    // SAFETY: these bridge functions run on the creating thread with a live VM.
    unsafe {
        let lib = &context.api._library;
        let work = lib
            .get::<unsafe extern "C" fn(Ref) -> bool>(b"TBDrainTasks")
            .is_ok_and(|drain| drain(context.ctx));
        work || STATE.with_borrow(|s| s.addons)
            && lib
                .get::<unsafe extern "C" fn() -> bool>(b"TBAddonPending")
                .is_ok_and(|pending| pending())
    }
}

pub(super) fn run(context: &Context) -> Result<()> {
    let mut waiting = Vec::<(TcpStream, Instant)>::new();
    loop {
        if super::workers::stopped() {
            return Ok(());
        }
        let addons = STATE.with_borrow(|s| s.addons);
        if addons {
            context.evaluate("__tbPollAddons()", "tb:addons")?;
        }
        let pending = drain_tasks(context);
        let (listening, wake) = STATE.with_borrow(|s| {
            let listening = s.listener.is_some();
            (listening, if s.idle && !listening { None } else { s.wake })
        });
        if !listening
            && (pending || addons && wake.is_some())
            && wake.is_none_or(|t| t > Instant::now() + Duration::from_millis(1))
        {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        if let Some(deadline) = wake
            && (!listening || deadline <= Instant::now())
        {
            tick(context, deadline)?;
            continue;
        }
        if !listening {
            return Ok(());
        }
        let connection = STATE.with_borrow(|s| {
            let listener = s.listener.as_ref().unwrap();
            listener.set_nonblocking(
                wake.is_some()
                    || addons
                    || pending
                    || !waiting.is_empty()
                    || super::workers::is_worker(),
            )?;
            listener.accept()
        });
        match connection {
            Ok((stream, _)) => {
                stream.set_nonblocking(true)?;
                if waiting.len() < 128 {
                    waiting.push((stream, Instant::now()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
        // Browsers preconnect before sending a request. Never block other tabs
        // or the JS loop waiting for a speculative connection's first byte.
        let mut ready = false;
        let mut buf = [0; 16384];
        waiting.retain_mut(|(stream, since)| {
            if since.elapsed() > Duration::from_secs(5) {
                return false;
            }
            match stream.peek(&mut buf) {
                Ok(0) => return false,
                Ok(n) if n < buf.len() && !buf[..n].windows(4).any(|v| v == b"\r\n\r\n") => {
                    return true;
                }
                Err(e) => return e.kind() == std::io::ErrorKind::WouldBlock,
                _ => {}
            }
            ready = true;
            if let Err(error) = respond(context, stream) {
                eprintln!("tb: HTTP: {error}");
                let _ = stream.write_all(
                    b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                );
            }
            false
        });
        if !ready {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

// One request per connection. Reject unsupported framing rather than guessing
// where a second request begins. Never insert network input into JS source.
fn respond(context: &Context, socket: &mut TcpStream) -> Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut buf = [0; 16384];
    let mut used = 0;
    let mut headers = [httparse::EMPTY_HEADER; 64];
    loop {
        let n = socket.read(&mut buf[used..])?;
        if n == 0 {
            return Err(fail("missing or oversized request headers"));
        }
        let start = used.saturating_sub(3);
        used += n;
        if buf[start..used].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let mut req = httparse::Request::new(&mut headers);
    let httparse::Status::Complete(offset) = req
        .parse(&buf[..used])
        .map_err(|_| fail("invalid HTTP request"))?
    else {
        return Err(fail("incomplete headers"));
    };
    let method = req.method.unwrap();
    let path = req.path.unwrap();
    if !path.starts_with('/') {
        return Err(fail("expected an HTTP path"));
    }
    let mut fields = Vec::new();
    let mut size = None;
    let mut host = None;
    for field in req.headers.iter() {
        let value = std::str::from_utf8(field.value)?;
        if field.name.eq_ignore_ascii_case("content-length") {
            if size.is_some() {
                return Err(fail("duplicate content-length"));
            }
            size = Some(value.parse::<usize>()?);
        } else if field.name.eq_ignore_ascii_case("transfer-encoding")
            || field.name.eq_ignore_ascii_case("expect")
        {
            return Err(fail("unsupported HTTP framing"));
        } else if field.name.eq_ignore_ascii_case("host") {
            if host.is_some() || value.is_empty() || value.contains(['/', '\\', ' ', '@', '#', '?'])
            {
                return Err(fail("invalid host"));
            }
            host = Some(value);
        }
        fields.push((field.name, value));
    }
    let size = size.unwrap_or(0);
    if size > 1024 * 1024 {
        return Err(fail("request exceeds 1 MiB"));
    }
    let mut body = vec![0; size];
    let received = size.min(used - offset);
    body[..received].copy_from_slice(&buf[offset..offset + received]);
    socket.read_exact(&mut body[received..])?;
    let url = format!("http://{}{path}", host.unwrap_or("localhost"));
    let upgrade = fields
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("upgrade"));
    let id = if upgrade {
        let stream = socket.try_clone()?;
        stream.set_nonblocking(true)?;
        Some(STATE.with_borrow_mut(|s| {
            s.next_socket += 1;
            s.sockets.insert(s.next_socket, stream);
            s.next_socket
        }))
    } else {
        None
    };
    let head = if upgrade {
        STANDARD.encode(&buf[offset + received..used])
    } else {
        String::new()
    };
    let data =
        serde_json::to_string(&(method, url, fields, std::str::from_utf8(&body)?, id, head))?;
    let api = context.api;
    let key = api.string("__tbRequest");
    // SAFETY: only pass copied string data to the active JSC context.
    unsafe {
        let global = (api.JSContextGetGlobalObject)(context.ctx);
        let value = string_value(api, context.ctx, &data);
        (api.JSObjectSetProperty)(context.ctx, global, key, value, 0, std::ptr::null_mut());
        (api.JSStringRelease)(key);
    }
    STATE.with_borrow_mut(|s| s.response = None);
    context.evaluate("__tbDispatch(__tbRequest)", "tb:http")?;
    if upgrade {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let reply = loop {
        if let Some(value) = STATE.with_borrow_mut(|s| s.response.take()) {
            break value;
        }
        if Instant::now() >= deadline {
            return Err(fail("HTTP handler timed out"));
        }
        let pending = drain_tasks(context);
        if pending || STATE.with_borrow(|s| s.addons) {
            context.evaluate("__tbPollAddons()", "tb:addons")?;
            if STATE.with_borrow(|s| s.response.is_some()) {
                continue;
            }
            if STATE.with_borrow(|s| {
                s.wake
                    .is_none_or(|t| t > Instant::now() + Duration::from_millis(1))
            }) {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
        }
        let Some(wake) = STATE.with_borrow(|s| s.wake) else {
            break "[500,[],\"Handler did not return a response\"]".into();
        };
        tick(context, wake)?;
    };
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Body {
        Text(String),
        Bytes { base64: String },
    }
    let (status, headers, body): (u16, Vec<(String, String)>, Body) = serde_json::from_str(&reply)?;
    let body = match body {
        Body::Text(text) => text.into_bytes(),
        Body::Bytes { base64 } => STANDARD.decode(base64)?,
    };
    if !(200..600).contains(&status) {
        return Err(fail("invalid response status"));
    }
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\n");
    for (name, value) in headers {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || value.contains(['\r', '\n', '\0'])
        {
            return Err(fail("invalid response header"));
        }
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "connection" | "transfer-encoding" | "content-length"
        ) {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !matches!(status, 204 | 304) {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    socket.write_all(head.as_bytes())?;
    if method != "HEAD" && !matches!(status, 204 | 304) {
        socket.write_all(&body)?;
    }
    Ok(())
}
