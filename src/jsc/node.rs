use crate::{Result, fail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    env,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

thread_local! {
    static START: Cell<Instant> = Cell::new(Instant::now());
    static EXIT_CODE: Cell<u8> = const { Cell::new(0) };
    // JS descriptors must never give scripts access to unrelated host handles.
    static FILES: RefCell<Vec<Option<File>>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn exit_code() -> u8 {
    EXIT_CODE.get()
}

pub(super) fn builtin(name: &str) -> Option<&'static str> {
    macro_rules! module {
        ($key:literal, $exports:literal) => {
            concat!(
                "const api = globalThis.__tbBuiltins['",
                $key,
                "']; export default api; export const {",
                $exports,
                "} = api;"
            )
        };
    }
    Some(match name {
        "fs" => module!(
            "fs",
            "constants, promises, Stats, Dirent, existsSync, createReadStream, watch, FSWatcher,
            accessSync, appendFileSync, closeSync, copyFileSync, fstatSync, lstatSync,
            mkdirSync, mkdtempSync, openSync, readSync, readdirSync, readFileSync,
            readlinkSync, realpathSync, renameSync, rmSync, rmdirSync, statSync,
            unlinkSync, writeFileSync, writeSync, access, appendFile, close, copyFile,
            fstat, lstat, mkdir, mkdtemp, open, read, readdir, readFile, readlink,
            realpath, rename, rm, rmdir, stat, unlink, write, writeFile"
        ),
        "fs/promises" => module!(
            "fs/promises",
            "constants, access, appendFile, copyFile,
            lstat, mkdir, mkdtemp, open, readdir, readFile, readlink, realpath, rename,
            rm, rmdir, stat, unlink, writeFile"
        ),
        "path" | "path/posix" | "path/win32" => {
            macro_rules! paths {
                ($key:literal) => {
                    module!($key, "basename, dirname, extname, format, isAbsolute, join,
                        normalize, parse, relative, resolve, delimiter, sep, posix, win32")
                };
            }
            match name {
                "path/posix" => paths!("path/posix"),
                "path/win32" => paths!("path/win32"),
                _ => paths!("path"),
            }
        }
        "url" => module!(
            "url",
            "URL, URLSearchParams, fileURLToPath, pathToFileURL, parse, format, resolve"
        ),
        "process" => module!(
            "process",
            "argv, argv0, env, execArgv, execPath, arch, platform, pid,
            version, versions, cwd, chdir, exit, hrtime, nextTick, stdin, stdout, stderr,
            uptime, getBuiltinModule"
        ),
        "perf_hooks" => module!("perf_hooks", "performance"),
        "buffer" => module!("buffer", "Buffer, atob, btoa"),
        _ => return None,
    })
}

fn string(value: &Value) -> Result<&str> {
    value.as_str().ok_or_else(|| fail("expected a string"))
}

fn path(value: &Value) -> Result<&Path> {
    let s = string(value)?;
    if s.contains('\0') {
        return Err(fail("EINVAL: path contains a null byte"));
    }
    Ok(Path::new(s))
}

fn number(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .ok_or_else(|| fail("expected a non-negative integer"))
}

fn millis(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64() * 1000.0,
        Err(e) => -e.duration().as_secs_f64() * 1000.0,
    }
}

fn kind(t: fs::FileType) -> &'static str {
    if t.is_file() {
        return "File";
    }
    if t.is_dir() {
        return "Directory";
    }
    if t.is_symlink() {
        return "SymbolicLink";
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if t.is_block_device() {
            return "BlockDevice";
        }
        if t.is_char_device() {
            return "CharacterDevice";
        }
        if t.is_fifo() {
            return "FIFO";
        }
        if t.is_socket() {
            return "Socket";
        }
    }
    "Unknown"
}

fn stats(m: fs::Metadata) -> Value {
    let mut result = json!({
        "kind": kind(m.file_type()), "size": m.len(),
        "mtimeMs": m.modified().ok().map(millis),
        "atimeMs": m.accessed().ok().map(millis),
        "birthtimeMs": m.created().ok().map(millis),
    });
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        result["mode"] = m.mode().into();
        result["dev"] = m.dev().into();
        result["ino"] = m.ino().into();
        result["nlink"] = m.nlink().into();
        result["uid"] = m.uid().into();
        result["gid"] = m.gid().into();
        result["rdev"] = m.rdev().into();
        result["blksize"] = m.blksize().into();
        result["blocks"] = m.blocks().into();
        result["ctimeMs"] = (m.ctime() as f64 * 1000.0 + m.ctime_nsec() as f64 / 1e6).into();
    }
    #[cfg(windows)]
    {
        let ty = if m.is_dir() { 0o040000 } else { 0o100000 };
        result["mode"] = (ty
            | if m.permissions().readonly() {
                0o444
            } else {
                0o666
            })
        .into();
        result["ctimeMs"] = result["birthtimeMs"].clone();
    }
    result
}

// The bridge transports text. Latin-1 provides a reversible one-code-unit-per-byte
// representation for typed arrays; plain UTF-8 file I/O avoids that round trip.
fn decode<'a>(text: &'a str, encoding: &str) -> Result<Cow<'a, [u8]>> {
    Ok(match encoding {
        "utf8" => Cow::Borrowed(text.as_bytes()),
        "ascii" | "latin1" if text.is_ascii() => Cow::Borrowed(text.as_bytes()),
        "ascii" | "latin1" => Cow::Owned(text.encode_utf16().map(|c| c as u8).collect()),
        "utf16le" => Cow::Owned(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        "base64" | "base64url" => {
            let mut data: Vec<u8> = text
                .bytes()
                .take_while(|&c| c != b'=')
                .filter(|c| !c.is_ascii_whitespace())
                .map(|c| match c {
                    b'-' => b'+',
                    b'_' => b'/',
                    _ => c,
                })
                .collect();
            while !data.len().is_multiple_of(4) {
                data.push(b'=');
            }
            Cow::Owned(STANDARD.decode(data)?)
        }
        "hex" => {
            let mut data = Vec::with_capacity(text.len() / 2);
            for pair in text.as_bytes().as_chunks::<2>().0 {
                let Some(hi) = (pair[0] as char).to_digit(16) else {
                    break;
                };
                let Some(lo) = (pair[1] as char).to_digit(16) else {
                    break;
                };
                data.push((hi * 16 + lo) as u8);
            }
            Cow::Owned(data)
        }
        _ => return Err(fail(format!("unsupported encoding: {encoding}"))),
    })
}

fn encode(bytes: &[u8], encoding: &str) -> Result<String> {
    let text = match encoding {
        "utf8" => return Ok(serde_json::to_string(&String::from_utf8_lossy(bytes))?),
        "utf8-strict" => return Ok(serde_json::to_string(std::str::from_utf8(bytes)?)?),
        "latin1" => bytes.iter().map(|&c| char::from(c)).collect(),
        "ascii" => bytes.iter().map(|&c| char::from(c & 127)).collect(),
        "utf16le" => String::from_utf16_lossy(
            &bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes(*p))
                .collect::<Vec<_>>(),
        ),
        "base64" => STANDARD.encode(bytes),
        "base64url" => URL_SAFE_NO_PAD.encode(bytes),
        "hex" => {
            const HEX: &[u8] = b"0123456789abcdef";
            let mut s = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                s.push(HEX[(b >> 4) as usize] as char);
                s.push(HEX[(b & 15) as usize] as char);
            }
            s
        }
        _ => return Err(fail(format!("unsupported encoding: {encoding}"))),
    };
    Ok(serde_json::to_string(&text)?)
}

fn open(path: &Path, flag: &str, mode: u32) -> Result<File> {
    let mut opts = OpenOptions::new();
    match flag {
        "r" | "r+" => opts.read(true).write(flag == "r+"),
        "w" | "w+" | "wx" | "wx+" => opts
            .write(true)
            .read(flag.ends_with('+'))
            .create(true)
            .create_new(flag.contains('x'))
            .truncate(true),
        "a" | "a+" | "ax" | "ax+" => opts
            .append(true)
            .read(flag.ends_with('+'))
            .create(true)
            .create_new(flag.contains('x')),
        _ => return Err(fail(format!("unsupported file open flag: {flag}"))),
    };
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, mode);
    #[cfg(not(unix))]
    let _ = mode;
    Ok(opts.open(path)?)
}

fn file<T>(fd: &Value, op: impl FnOnce(&mut File) -> io::Result<T>) -> Result<T> {
    let index = number(fd)?
        .checked_sub(3)
        .ok_or_else(|| fail("EBADF: invalid descriptor"))?;
    FILES.with_borrow_mut(|files| {
        let file = files
            .get_mut(usize::try_from(index)?)
            .and_then(Option::as_mut)
            .ok_or_else(|| fail("EBADF: closed or unknown descriptor"))?;
        Ok(op(file)?)
    })
}

fn positioned(
    f: &mut File,
    pos: &Value,
    op: impl FnOnce(&mut File) -> io::Result<usize>,
) -> io::Result<usize> {
    if pos.is_null() || pos.as_i64() == Some(-1) {
        return op(f);
    }
    let offset = pos
        .as_u64()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let current = f.stream_position()?;
    f.seek(SeekFrom::Start(offset))?;
    let result = op(f);
    f.seek(SeekFrom::Start(current))?;
    result
}

fn remove(target: &Path, recursive: bool) -> io::Result<()> {
    // Do not descend into symlinks or recursively remove cwd, its ancestors or a root.
    if !target.symlink_metadata()?.is_dir() {
        return fs::remove_file(target);
    }
    if !recursive {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let resolved = target.canonicalize()?;
    if resolved.parent().is_none() || env::current_dir()?.canonicalize()?.starts_with(resolved) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to remove working directory or root",
        ));
    }
    fs::remove_dir_all(target)
}

fn copy(src: &Path, dst: &Path, exclusive: bool) -> io::Result<()> {
    let mut input = File::open(src)?;
    let meta = input.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .create_new(exclusive)
        .open(dst)?;
    // Opening the destination with truncate(true) could erase the source via an alias.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let other = output.metadata()?;
        if (meta.dev(), meta.ino()) == (other.dev(), other.ino()) {
            return Ok(());
        }
    }
    #[cfg(not(unix))]
    if src.canonicalize()? == dst.canonicalize()? {
        return Ok(());
    }
    output.set_len(0)?;
    io::copy(&mut input, &mut output)?;
    output.set_permissions(meta.permissions())
}

fn dispatch(op: &str, a: &Value) -> Result<String> {
    let value = match op {
        "init" => {
            START.set(Instant::now());
            EXIT_CODE.set(0);
            FILES.with_borrow_mut(Vec::clear);
            let vars: serde_json::Map<_, _> = env::vars_os()
                .filter_map(|(k, v)| {
                    Some((k.into_string().ok()?, Value::String(v.into_string().ok()?)))
                })
                .collect();
            json!({
                "version": env!("CARGO_PKG_VERSION"), "env": vars,
                "platform": match env::consts::OS { "windows" => "win32", "macos" => "darwin", os => os },
                "arch": match env::consts::ARCH { "x86_64" => "x64", "x86" => "ia32", "aarch64" => "arm64", arch => arch },
                "tty": [io::stdin().is_terminal(), io::stdout().is_terminal(), io::stderr().is_terminal()],
                "timeOrigin": millis(SystemTime::now()) - START.get().elapsed().as_secs_f64() * 1000.0,
            })
        }
        "exitCode" => {
            EXIT_CODE.set(number(&a[1])? as u8);
            Value::Null
        }
        "exit" | "chdir" if super::workers::is_worker() => {
            return Err(fail(format!("process.{op} is unavailable in a worker")));
        }
        "exit" => std::process::exit(exit_code().into()),
        "now" => return Ok(START.get().elapsed().as_nanos().to_string()),
        "cwd" => return Ok(serde_json::to_string(&env::current_dir()?)?),
        "chdir" => {
            env::set_current_dir(path(&a[1])?)?;
            Value::Null
        }
        "transcode" => return encode(&decode(string(&a[1])?, string(&a[2])?)?, string(&a[3])?),
        "exists" => path(&a[1])?.exists().into(),
        "access" => {
            let target = path(&a[1])?;
            let mode = u32::try_from(number(&a[2])?)?;
            #[cfg(unix)]
            {
                use rustix::fs::{Access, access};
                let flags = Access::from_bits(mode as _)
                    .ok_or_else(|| fail("EINVAL: invalid access mode"))?;
                access(target, flags).map_err(io::Error::from)?;
            }
            #[cfg(not(unix))]
            if target.metadata()?.permissions().readonly() && mode & 2 != 0 {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
            }
            Value::Null
        }
        "stat" => stats(path(&a[1])?.metadata()?),
        "lstat" => stats(path(&a[1])?.symlink_metadata()?),
        "fstat" => stats(file(&a[1], |f| f.metadata())?),
        "realpath" => return Ok(serde_json::to_string(&path(&a[1])?.canonicalize()?)?),
        "readlink" => return Ok(serde_json::to_string(&fs::read_link(path(&a[1])?)?)?),
        "readdir" => {
            let entries = fs::read_dir(path(&a[1])?)?;
            let name = |entry: &fs::DirEntry| {
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| fail("non-UTF-8 filename"))
            };
            if a[2] == true {
                let mut listed = Vec::new();
                for entry in entries {
                    let entry = entry?;
                    listed.push((name(&entry)?, kind(entry.file_type()?)));
                }
                listed.sort_unstable();
                return Ok(serde_json::to_string(&listed)?);
            }
            let mut listed = entries
                .map(|entry| name(&entry?))
                .collect::<Result<Vec<_>>>()?;
            listed.sort_unstable();
            return Ok(serde_json::to_string(&listed)?);
        }
        "mkdir" => {
            let target = path(&a[1])?;
            let recursive = a[2] == true;
            let mut options = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut options, u32::try_from(number(&a[3])?)?);
            let first = if recursive {
                target
                    .ancestors()
                    .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
                    .last()
            } else {
                None
            };
            if target.as_os_str().is_empty() {
                return Err(io::Error::from(io::ErrorKind::NotFound).into());
            }
            options.recursive(recursive).create(target)?;
            return Ok(serde_json::to_string(&first)?);
        }
        "mkdtemp" => {
            let raw = string(&a[1])?;
            let split = raw.rfind(std::path::is_separator).map_or(0, |i| i + 1);
            let (parent, prefix) = raw.split_at(split);
            let dir = tempfile::Builder::new()
                .prefix(prefix)
                .tempdir_in(if parent.is_empty() { "." } else { parent })?
                .keep();
            let generated = dir
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| fail("invalid temporary path"))?;
            return Ok(serde_json::to_string(&format!("{parent}{generated}"))?);
        }
        "rename" => {
            fs::rename(path(&a[1])?, path(&a[2])?)?;
            Value::Null
        }
        "copyFile" => {
            copy(path(&a[1])?, path(&a[2])?, a[3] == true)?;
            Value::Null
        }
        "unlink" => {
            fs::remove_file(path(&a[1])?)?;
            Value::Null
        }
        "rmdir" => {
            fs::remove_dir(path(&a[1])?)?;
            Value::Null
        }
        "rm" => {
            if let Err(e) = remove(path(&a[1])?, a[2] == true)
                && !(a[3] == true && e.kind() == io::ErrorKind::NotFound)
            {
                return Err(e.into());
            }
            Value::Null
        }
        "open" => {
            let handle = open(path(&a[1])?, string(&a[2])?, u32::try_from(number(&a[3])?)?)?;
            FILES.with_borrow_mut(|files| {
                let slot = files
                    .iter()
                    .position(Option::is_none)
                    .unwrap_or(files.len());
                if slot == files.len() {
                    files.push(None);
                }
                files[slot] = Some(handle);
                Value::from(slot + 3)
            })
        }
        "close" => {
            let fd = usize::try_from(number(&a[1])?)?;
            let closed = FILES.with_borrow_mut(|files| {
                fd.checked_sub(3)
                    .and_then(|i| files.get_mut(i))
                    .and_then(Option::take)
            });
            if closed.is_none() {
                return Err(fail("EBADF: closed or unknown descriptor"));
            }
            Value::Null
        }
        "read" => {
            let mut buf = vec![0; number(&a[2])?.min(1 << 20) as usize];
            let n = if a[1] == 0 {
                io::stdin().read(&mut buf)?
            } else {
                file(&a[1], |f| positioned(f, &a[3], |f| f.read(&mut buf)))?
            };
            return encode(&buf[..n], "latin1");
        }
        "readFile" => {
            let mut buf = Vec::new();
            if a[1] == 0 {
                io::stdin().read_to_end(&mut buf)?;
            } else if a[1].is_number() {
                file(&a[1], |f| f.read_to_end(&mut buf))?;
            } else if a[3] == "r" {
                buf = fs::read(path(&a[1])?)?;
            } else {
                open(path(&a[1])?, string(&a[3])?, 0o666)?.read_to_end(&mut buf)?;
            }
            return encode(&buf, string(&a[2])?);
        }
        "writeFile" | "write" => {
            let bytes = decode(string(&a[2])?, string(&a[3])?)?;
            if a[1] == 1 {
                let mut output = io::stdout().lock();
                output.write_all(&bytes)?;
                output.flush()?;
            } else if a[1] == 2 {
                io::stderr().write_all(&bytes)?;
            } else if op == "write" {
                let n = file(&a[1], |f| positioned(f, &a[4], |f| f.write(&bytes)))?;
                return Ok(n.to_string());
            } else if a[1].is_number() {
                file(&a[1], |f| f.write_all(&bytes))?;
            } else {
                open(path(&a[1])?, string(&a[4])?, u32::try_from(number(&a[5])?)?)?
                    .write_all(&bytes)?;
            }
            bytes.len().into()
        }
        _ => return Err(fail(format!("unsupported node operation: {op}"))),
    };
    Ok(value.to_string())
}

pub(super) fn call(data: &str) -> Result<String> {
    let args: Value = serde_json::from_str(data)?;
    let op = string(&args[0])?;
    dispatch(op, &args).map_err(|err| {
        use io::ErrorKind::*;
        let Some(e) = err.downcast_ref::<io::Error>() else {
            return err;
        };
        let code = match e.kind() {
            NotFound => "ENOENT",
            PermissionDenied => "EACCES",
            AlreadyExists => "EEXIST",
            InvalidInput => "EINVAL",
            IsADirectory => "EISDIR",
            NotADirectory => "ENOTDIR",
            DirectoryNotEmpty => "ENOTEMPTY",
            StorageFull => "ENOSPC",
            ReadOnlyFilesystem => "EROFS",
            BrokenPipe => "EPIPE",
            CrossesDevices => "EXDEV",
            _ => "EIO",
        };
        fail(format!("{code}: {e}, {op} {}", args[1]))
    })
}
