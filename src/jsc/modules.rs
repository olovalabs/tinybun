use crate::{
    Result, fail,
    project::{check_name, read_json},
};
use serde_json::Value;
use std::{
    cell::RefCell,
    ffi::{CStr, c_char},
    fs,
    path::{Path, PathBuf},
};

fn builtin(name: &str) -> Option<&'static str> {
    match name {
        "assert" => Some(
            "const api=globalThis.__tbBuiltins.assert; export default api; export const {ok,equal,strictEqual,deepStrictEqual,fail,AssertionError}=api;",
        ),
        "v8" => Some(
            "const api=globalThis.__tbBuiltins.v8; export default api; export const {getHeapStatistics}=api;",
        ),
        "http" => Some(
            "const api=globalThis.__tbBuiltins.http; export default api; export const {createServer,get,STATUS_CODES,Server}=api;",
        ),
        "https" => Some(
            "const api=globalThis.__tbBuiltins.https; export default api; export const {createServer,get}=api;",
        ),
        "stream" => Some(
            "const api=globalThis.__tbBuiltins.stream; export default api; export const {Readable,Writable,Duplex,PassThrough}=api;",
        ),
        "http2" => Some(
            "const api=globalThis.__tbBuiltins.http2; export default api; export const {constants,createSecureServer}=api;",
        ),
        "tls" => Some(
            "const api=globalThis.__tbBuiltins.tls; export default api; export const {TLSSocket}=api;",
        ),
        "stream/promises" => Some(
            "const api=globalThis.__tbBuiltins['stream/promises']; export default api; export const {pipeline}=api;",
        ),
        "string_decoder" => Some(
            "const api=globalThis.__tbBuiltins.string_decoder; export default api; export const {StringDecoder}=api;",
        ),
        "querystring" => Some(
            "const api=globalThis.__tbBuiltins.querystring; export default api; export const {parse,stringify,escape,unescape}=api;",
        ),
        "zlib" => Some(
            "const api=globalThis.__tbBuiltins.zlib; export default api; export const {gzipSync,gunzipSync}=api;",
        ),
        "worker_threads" => Some(
            "const api=globalThis.__tbBuiltins.worker_threads; export default api; export const {Worker,MessageChannel,MessagePort,parentPort,threadId,isMainThread,workerData,receiveMessageOnPort}=api;",
        ),
        "dns" => Some(
            "const api=globalThis.__tbBuiltins.dns; export default api; export const {lookup,promises}=api;",
        ),
        "dns/promises" => Some(
            "const api=globalThis.__tbBuiltins.dns.promises; export default api; export const {lookup}=api;",
        ),
        "net" => Some(
            "const api=globalThis.__tbBuiltins.net; export default api; export const {isIP,isIPv4,isIPv6}=api;",
        ),
        "module" => Some(
            "const api=globalThis.__tbModule; export default api; export const {Module,createRequire,builtinModules,isBuiltin}=api;",
        ),
        "crypto" => Some(
            "const api=globalThis.__tbBuiltins.crypto; export default api; export const {hash,createHash,timingSafeEqual,randomBytes,getRandomValues,randomUUID}=api;",
        ),
        "tty" => Some(
            "const api=globalThis.__tbBuiltins.tty; export default api; export const {isatty}=api;",
        ),
        "os" => Some(
            "const api=globalThis.__tbBuiltins.os; export default api; export const {platform,arch,availableParallelism,tmpdir,homedir,type,release,hostname,EOL}=api;",
        ),
        "timers/promises" => Some(
            "export const setTimeout=(ms,value)=>Bun.sleep(ms).then(()=>value); export default {setTimeout};",
        ),
        _ => super::node::builtin(name).or_else(|| super::node_extra::builtin(name)),
    }
}

pub(super) fn file_url(path: &Path) -> Result<String> {
    use std::fmt::Write;
    let path = path
        .to_str()
        .ok_or_else(|| fail("module paths must be UTF-8"))?;
    let mut url = String::from(if cfg!(windows) { "file:///" } else { "file://" });
    for byte in path.bytes() {
        match byte {
            b'\\' if cfg!(windows) => url.push('/'),
            b'/' | b':' | b'-' | b'.' | b'_' | b'~' => url.push(byte.into()),
            b if b.is_ascii_alphanumeric() => url.push(b.into()),
            _ => write!(url, "%{byte:02X}").unwrap(),
        }
    }
    Ok(url)
}
fn path_from_url(url: &str) -> Result<PathBuf> {
    let text = url
        .strip_prefix(if cfg!(windows) { "file:///" } else { "file://" })
        .ok_or_else(|| fail(format!("expected file URL: {url}")))?;
    let mut path = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|n| char::from(n).to_digit(16))
                    .ok_or_else(|| fail("invalid file URL escape"))
            };
            path.push((digit()? * 16 + digit()?) as u8);
        } else {
            path.push(b);
        }
    }
    let path = PathBuf::from(String::from_utf8(path)?);
    if !path.is_absolute() {
        return Err(fail("expected an absolute file URL"));
    }
    Ok(path)
}
fn conditional(target: &Value, require: bool) -> Option<&str> {
    match target {
        Value::String(s) => Some(s),
        Value::Array(targets) => targets.iter().find_map(|t| conditional(t, require)),
        Value::Object(_) => [
            "node",
            if require { "require" } else { "import" },
            "default",
        ]
        .into_iter()
        .find_map(|k| target.get(k).and_then(|t| conditional(t, require))),
        _ => None,
    }
}
fn entry(folder: &Path, sub: &str, require: bool) -> Result<PathBuf> {
    let manifest = read_json::<Value>(&folder.join("package.json"))?.unwrap_or_default();
    if let Some(exports) = manifest.get("exports") {
        let key = if sub.is_empty() {
            ".".to_string()
        } else {
            format!("./{sub}")
        };
        let target = exports
            .get(&key)
            .or_else(|| (key == ".").then_some(exports))
            .and_then(|t| conditional(t, require))
            .and_then(|s| s.strip_prefix("./"))
            .ok_or_else(|| {
                fail(format!(
                    "package {} does not export {key}",
                    folder.display()
                ))
            })?;
        crate::project::check_relative(Path::new(target))?;
        return Ok(folder.join(target));
    }
    let target = if !sub.is_empty() {
        sub
    } else {
        manifest["main"].as_str().unwrap_or("index.js")
    };
    Ok(folder.join(target))
}
fn package(spec: &str, base: &Path, require: bool) -> Result<PathBuf> {
    let split = spec
        .match_indices('/')
        .nth(usize::from(spec.starts_with('@')))
        .map_or(spec.len(), |(n, _)| n);
    let (name, sub) = spec.split_at(split);
    check_name(name)?;
    let sub = sub.trim_start_matches('/');
    if !sub.is_empty() {
        crate::project::check_relative(Path::new(sub))?;
    }
    for dir in base.ancestors() {
        let folder = dir.join("node_modules").join(name);
        if folder.is_dir() {
            return entry(&folder, sub, require);
        }
    }
    Err(fail(format!(
        "cannot find package {name} from {}",
        base.display()
    )))
}
fn canonical(path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .map_err(|e| fail(format!("{}: {e}", path.display())))?;
    #[cfg(windows)]
    let path = dunce::simplified(&path).to_owned();
    Ok(path)
}
fn resolve(spec: &str, parent: &str, require: bool) -> Result<String> {
    if let Some(name) = spec.strip_prefix("node:") {
        if builtin(name).is_none() {
            return Err(fail(format!("unsupported TinyBun runtime module: {spec}")));
        }
        return Ok(spec.into());
    }
    if builtin(spec).is_some() {
        return Ok(format!("node:{spec}"));
    }
    let mut path = if spec.starts_with("file://") {
        path_from_url(spec)?
    } else if Path::new(spec).is_absolute() {
        spec.into()
    } else {
        let base = if parent.starts_with("file://") {
            path_from_url(parent)?
                .parent()
                .ok_or_else(|| fail("missing module directory"))?
                .to_owned()
        } else {
            std::env::current_dir()?
        };
        if spec.starts_with("./") || spec.starts_with("../") {
            base.join(spec)
        } else {
            let mut local = None;
            for dir in base.ancestors() {
                if dir.ends_with("node_modules") {
                    break;
                }
                let Some(manifest) = read_json::<Value>(&dir.join("package.json"))? else {
                    continue;
                };
                if spec.starts_with('#') {
                    let target = conditional(&manifest["imports"][spec], require)
                        .ok_or_else(|| fail(format!("undefined package import {spec}")))?;
                    local = Some(match target.strip_prefix("./") {
                        Some(relative) => {
                            crate::project::check_relative(Path::new(relative))?;
                            dir.join(relative)
                        }
                        None => package(target, dir, require)?,
                    });
                } else if let Some(name) = manifest["name"].as_str()
                    && manifest.get("exports").is_some()
                    && (spec == name || spec.strip_prefix(name).is_some_and(|s| s.starts_with('/')))
                {
                    local = Some(entry(
                        dir,
                        spec[name.len()..].trim_start_matches('/'),
                        require,
                    )?);
                }
                break;
            }
            match local {
                Some(path) => path,
                None => package(spec, &base, require)?,
            }
        }
    };
    if require && !path.is_file() {
        if path.is_dir() {
            path = entry(&path, "", true)?;
        }
        if !path.is_file() {
            for ext in ["js", "json", "node"] {
                let mut candidate = path.clone();
                candidate.add_extension(ext);
                if candidate.is_file() {
                    path = candidate;
                    break;
                }
            }
        }
    }
    file_url(&canonical(&path)?)
}
fn source(key: &str) -> Result<String> {
    if let Some(name) = key.strip_prefix("node:") {
        return builtin(name)
            .map(str::to_owned)
            .ok_or_else(|| fail(format!("unsupported TinyBun runtime module: {key}")));
    }
    let path = path_from_url(key)?;
    let ext = path.extension().and_then(|s| s.to_str());
    if matches!(ext, Some("node" | "cjs")) || ext == Some("js") && is_commonjs(&path)? {
        return Ok(format!(
            "export default globalThis.__tbModule.createRequire(import.meta.url)({});",
            serde_json::to_string(&path)?
        ));
    }
    let mut source = fs::read_to_string(&path)?;
    if source.starts_with("#!") {
        source.replace_range(..2, "//");
    }
    if ext == Some("json") {
        serde_json::from_str::<Value>(&source)?;
        return Ok(format!(
            "export default JSON.parse({});",
            serde_json::to_string(&source)?
        ));
    }
    Ok(source)
}

fn is_commonjs(path: &Path) -> Result<bool> {
    for folder in path.ancestors().skip(1) {
        if folder.ends_with("node_modules") {
            break;
        }
        if let Some(pkg) = read_json::<Value>(&folder.join("package.json"))? {
            return Ok(pkg["type"] == "commonjs"
                || (pkg["type"].is_null()
                    && path.ancestors().any(|p| p.ends_with("node_modules"))));
        }
    }
    Ok(false)
}

pub(super) fn system(op: &str, data: &str) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::Digest;
    match op {
        "ip" => Ok(match data.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(_)) => "4",
            Ok(std::net::IpAddr::V6(_)) => "6",
            Err(_) => "0",
        }
        .to_owned()),
        #[cfg(unix)]
        "release" => Ok(rustix::system::uname()
            .release()
            .to_string_lossy()
            .into_owned()),
        #[cfg(unix)]
        "hostname" => Ok(rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()),
        "lookup" => {
            use std::net::ToSocketAddrs;
            let addresses: Vec<_> = (data, 0)
                .to_socket_addrs()?
                .map(|s| (s.ip().to_string(), if s.is_ipv4() { 4 } else { 6 }))
                .collect();
            Ok(serde_json::to_string(&addresses)?)
        }
        "random" => {
            let n = data.parse::<usize>()?;
            if n > 65536 {
                return Err(fail("random fill exceeds 65536 bytes"));
            }
            let mut bytes = vec![0; n];
            getrandom::fill(&mut bytes).map_err(|e| fail(e.to_string()))?;
            Ok(STANDARD.encode(bytes))
        }
        "equal" => {
            let (a, b) = data
                .split_once(':')
                .ok_or_else(|| fail("expected two byte strings"))?;
            let (a, b) = (STANDARD.decode(a)?, STANDARD.decode(b)?);
            if a.len() != b.len() {
                return Err(fail("inputs must have equal length"));
            }
            let mut diff = 0u8;
            for (x, y) in a.iter().zip(b) {
                diff |= std::hint::black_box(x ^ y);
            }
            Ok(u8::from(diff == 0).to_string())
        }
        "hash" => {
            let (algorithm, encoded) = data
                .split_once(':')
                .ok_or_else(|| fail("missing hash input"))?;
            let bytes = STANDARD.decode(encoded)?;
            Ok(match algorithm {
                "sha1" => STANDARD.encode(sha1::Sha1::digest(bytes)),
                "sha256" => STANDARD.encode(sha2::Sha256::digest(bytes)),
                "sha384" => STANDARD.encode(sha2::Sha384::digest(bytes)),
                "sha512" => STANDARD.encode(sha2::Sha512::digest(bytes)),
                _ => return Err(fail(format!("unsupported hash {algorithm}"))),
            })
        }
        "parallelism" => Ok(std::thread::available_parallelism()?.to_string()),
        "home" => Ok(std::env::home_dir()
            .ok_or_else(|| fail("home directory unavailable"))?
            .to_string_lossy()
            .into_owned()),
        "tmp" => Ok(std::env::temp_dir().to_string_lossy().into_owned()),
        _ => Err(fail("unknown system operation")),
    }
}

pub(super) fn transport(op: &str, data: &str) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{
        collections::BTreeMap,
        io::{Read, Write},
        sync::mpsc::{Receiver, TryRecvError, channel},
    };
    type Pending = BTreeMap<u32, Receiver<Result<Vec<u8>, String>>>;
    thread_local! {static REQUESTS:RefCell<Pending>=const{RefCell::new(BTreeMap::new())};}
    match op {
        "httpGet" => {
            let (url, accept): (String, String) = serde_json::from_str(data)?;
            REQUESTS.with_borrow_mut(|requests| {
                if requests.len() >= 32 {
                    return Err(fail("too many pending HTTP requests"));
                }
                let id = requests.last_key_value().map_or(1, |(n, _)| n + 1);
                let (tx, rx) = channel();
                std::thread::Builder::new().spawn(move || {
                    let _ = tx
                        .send(crate::registry::http_get(&url, &accept).map_err(|e| e.to_string()));
                })?;
                requests.insert(id, rx);
                Ok(id.to_string())
            })
        }
        "httpPoll" => REQUESTS.with_borrow_mut(|requests| {
            let id = data.parse::<u32>()?;
            let result = requests
                .get(&id)
                .ok_or_else(|| fail("unknown HTTP request"))?
                .try_recv();
            if matches!(result, Err(TryRecvError::Empty)) {
                return Ok("pending".into());
            }
            requests.remove(&id);
            Ok(format!("data:{}", STANDARD.encode(result?.map_err(fail)?)))
        }),
        "gzip" => {
            let mut gzip =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gzip.write_all(&STANDARD.decode(data)?)?;
            Ok(STANDARD.encode(gzip.finish()?))
        }
        "gunzip" => {
            let bytes = STANDARD.decode(data)?;
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&bytes[..])
                .take(32 * 1024 * 1024 + 1)
                .read_to_end(&mut out)?;
            if out.len() > 32 * 1024 * 1024 {
                return Err(fail("decompressed data exceeds 32 MiB"));
            }
            Ok(STANDARD.encode(out))
        }
        _ => Err(fail("unknown transport operation")),
    }
}

pub(super) fn require(data: &str) -> Result<String> {
    let (spec, parent): (String, String) = serde_json::from_str(data)?;
    let key = resolve(&spec, &parent, true)?;
    if key.starts_with("node:") {
        return Ok(key);
    }
    Ok(path_from_url(&key)?.to_string_lossy().into_owned())
}

// The bridge copies the result into a WTF::String before re-entering Rust.
thread_local! {static BUFFER:RefCell<String>=const{RefCell::new(String::new())};}
pub(super) type Callback =
    unsafe extern "C" fn(*const c_char, *const c_char, *mut usize, *mut bool) -> *const c_char;
pub(super) unsafe extern "C" fn load(
    key: *const c_char,
    parent: *const c_char,
    size: *mut usize,
    failed: *mut bool,
) -> *const c_char {
    let result = (|| -> Result<String> {
        // SAFETY: modules.cpp provides null-terminated UTF-8 for each non-null input.
        let key = unsafe { CStr::from_ptr(key) }.to_str()?;
        if parent.is_null() {
            source(key)
        } else {
            resolve(key, unsafe { CStr::from_ptr(parent) }.to_str()?, false)
        }
    })();
    BUFFER.with_borrow_mut(|buf| {
        // SAFETY: both output pointers belong to the current C++ stack frame.
        unsafe {
            *failed = result.is_err();
        }
        *buf = result.unwrap_or_else(|e| e.to_string());
        unsafe {
            *size = buf.len();
        }
        buf.as_ptr().cast()
    })
}
