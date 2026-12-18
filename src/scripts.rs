use crate::{
    Result, fail,
    project::{self, Project},
};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    thread,
};

pub fn bin_name(name: &str) -> Result<String> {
    project::check_name(name)?;
    if name.contains('/') {
        return Err(fail("expected a binary name, not a path"));
    }
    Ok(if cfg!(windows) {
        format!("{name}.cmd")
    } else {
        name.to_owned()
    })
}

fn is_module(file: &Path) -> Result<bool> {
    match file.extension().and_then(|ext| ext.to_str()) {
        Some("mjs") => return Ok(true),
        Some("js") => {}
        // An extensionless bin may just as well be a shell script or a native executable.
        None => {
            let mut prefix = [0; 256];
            let n = fs::File::open(file)?.read(&mut prefix)?;
            let line = prefix[..n].split(|&b| b == b'\n').next().unwrap();
            if !line.starts_with(b"#!")
                || !line[2..]
                    .split(u8::is_ascii_whitespace)
                    .any(|word| word == b"node" || word.ends_with(b"/node"))
            {
                return Ok(false);
            }
        }
        _ => return Ok(false),
    }
    // A dependency without its own package type never inherits the app's type.
    for dir in file.ancestors().skip(1) {
        if dir.ends_with("node_modules") {
            break;
        }
        if let Some(pkg) = project::read_json::<serde_json::Value>(&dir.join("package.json"))? {
            return Ok(pkg.get("type").and_then(|v| v.as_str()) == Some("module"));
        }
    }
    Ok(false)
}

fn module_bin(path: &Path, entry: Option<&Path>) -> Result<Option<PathBuf>> {
    let file = if let Some(entry) = entry {
        entry.canonicalize()?
    } else if path.is_symlink() {
        path.canonicalize()?
    } else {
        #[cfg(unix)]
        return Ok(None);
        // On Windows install_bin writes a .cmd file instead of a symlink.
        #[cfg(windows)]
        {
            if path.extension().is_none_or(|ext| ext != "cmd") {
                return Ok(None);
            }
            let shim = fs::read_to_string(path)?;
            let Some(command) = shim.strip_prefix("@echo off\r\n") else {
                return Ok(None);
            };
            let Some(target) = command
                .strip_prefix("node ")
                .unwrap_or(command)
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix("\" %*\r\n"))
            else {
                return Ok(None);
            };
            Path::new(target).canonicalize()?
        }
    };
    #[cfg(windows)]
    let file = dunce::simplified(&file).to_owned();
    Ok(is_module(&file)?.then_some(file))
}

pub fn run_bin(
    path: &Path,
    entry: Option<&Path>,
    cwd: &Path,
    root: &Path,
    args: &[OsString],
) -> Result<u8> {
    let mut command = if let Some(file) = module_bin(path, entry)? {
        let mut command = Command::new(env::current_exe()?);
        command.arg("__module").arg(file);
        command
    } else {
        Command::new(path)
    };
    let status = command
        .current_dir(cwd)
        .env("PATH", script_env(bin_dirs(root, cwd))?)
        .args(args)
        .status()
        .map_err(|e| fail(format!("could not run {}: {e}", path.display())))?;
    Ok(exit_status(status))
}

pub fn execute(cwd: &Path, command: &str, args: &[OsString]) -> Result<u8> {
    let mut target = match command {
        "run" | "exec" => None,
        _ => Some(command),
    };
    let mut mode = None;
    let mut extra = Vec::new();
    let mut workspace = None;
    let mut filter = None;
    let mut optional = false;
    let mut rest = args;
    while let Some((arg, tail)) = rest.split_first() {
        match arg.to_str() {
            Some("--") => {
                rest = tail;
                break;
            }
            Some("-w" | "--workspace" | "--filter" | "-F") => {
                let value = tail
                    .first()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| fail("missing workspace name or pattern"))?;
                if arg == "-w" || arg == "--workspace" {
                    workspace = Some(value);
                } else {
                    filter = Some(value);
                }
                rest = &tail[1..];
            }
            Some("--workspaces") => {
                filter.get_or_insert("*");
                rest = tail;
            }
            Some(value @ ("--parallel" | "--sequential")) if command == "run" => {
                if mode.is_some_and(|old| old != value) {
                    return Err(fail("choose --parallel or --sequential, not both"));
                }
                mode = Some(value);
                rest = tail;
            }
            Some("--if-present") => {
                optional = true;
                rest = tail;
            }
            Some(value) if !value.starts_with('-') && (target.is_none() || mode.is_some()) => {
                if target.is_none() {
                    target = Some(value);
                } else {
                    extra.push(value);
                }
                rest = tail;
            }
            _ if target.is_some() => break,
            _ => return Err(fail("expected a script, file or binary name")),
        }
    }
    if workspace.is_some() && filter.is_some() {
        return Err(fail("choose -w or --filter, not both"));
    }
    if command == "exec" && target.is_none() {
        return Err(fail("tb exec requires a binary name"));
    }
    if mode.is_some() && target.is_none() {
        return Err(fail("expected at least one script name"));
    }
    if command != "exec"
        && mode.is_none()
        && workspace.is_none()
        && filter.is_none()
        && let Some(name) = target
        && script_path(Path::new(name))
    {
        return run_file(cwd, Path::new(name), rest);
    }
    let project = Project::open(cwd)?;
    let selected = project.selection(workspace)?;
    let selected = selected.as_deref();
    // One name fans out at a workspace root; a list stays in the current package
    // unless the caller also selects workspaces.
    if mode.is_some() && extra.is_empty() && selected.is_none() && !project.workspaces.is_empty() {
        filter.get_or_insert("*");
    }
    let mut matched = Vec::new();
    let packages = if let Some(pattern) = filter {
        let path = pattern.strip_prefix("./");
        let glob = glob::Pattern::new(path.unwrap_or(pattern))?;
        for (name, workspace) in &project.workspaces {
            if (path.is_none() && glob.matches(name)) || glob.matches(&workspace.path) {
                matched.push(Some(name.as_str()));
            }
        }
        if matched.is_empty() && !optional {
            return Err(fail(format!("no workspaces match {pattern}")));
        }
        matched.as_slice()
    } else {
        std::slice::from_ref(&selected)
    };
    let run = |selected: Option<&str>, target: Option<&str>| -> Result<u8> {
        if let (Some(_), Some(name)) = (mode, target) {
            match selected {
                Some(package) => eprintln!("[{package}:{name}]"),
                None => eprintln!("[{name}]"),
            }
        } else if let Some(package) = selected.filter(|_| filter.is_some()) {
            eprintln!("[{package}]");
        }
        let (manifest, dir) = project.target(selected);
        let scripts = manifest
            .get("scripts")
            .and_then(serde_json::Value::as_object);
        let Some(name) = target else {
            if let Some(scripts) = scripts {
                for (name, body) in scripts {
                    if let Some(body) = body.as_str() {
                        println!("{name}: {body}");
                    }
                }
            }
            return Ok(0);
        };
        if command != "exec" {
            if let Some(body) = scripts
                .and_then(|scripts| scripts.get(name))
                .and_then(serde_json::Value::as_str)
            {
                let (path, _shims) = shell_env(&project.root, &dir)?;
                let run_script = |event: &str, body: &str, args: &[OsString]| -> Result<u8> {
                    let status = shell(body, args)?
                        .current_dir(&dir)
                        .env("PATH", &path)
                        .env("npm_lifecycle_event", event)
                        .env("npm_package_json", dir.join("package.json"))
                        .env("INIT_CWD", cwd)
                        .status()?;
                    Ok(exit_status(status))
                };
                let hook = |event: String| -> Result<u8> {
                    if let Some(body) = scripts
                        .and_then(|scripts| scripts.get(&event))
                        .and_then(serde_json::Value::as_str)
                    {
                        run_script(&event, body, &[])
                    } else {
                        Ok(0)
                    }
                };
                let before = hook(format!("pre{name}"))?;
                if before != 0 {
                    return Ok(before);
                }
                let result = run_script(name, body, rest)?;
                if result != 0 {
                    return Ok(result);
                }
                return hook(format!("post{name}"));
            }
            if script_path(Path::new(name)) {
                return run_file(&dir, Path::new(name), rest);
            }
        }
        if command != "test" {
            let filename = match bin_name(name) {
                Ok(filename) => filename,
                Err(_) if optional && command != "exec" => return Ok(0),
                Err(e) => return Err(e),
            };
            for base in [&dir, &project.root] {
                let path = base.join("node_modules/.bin").join(&filename);
                if path.is_file() {
                    return run_bin(&path, None, &dir, &project.root, rest);
                }
            }
        }
        if optional {
            return Ok(0);
        }
        Err(fail(format!(
            "no {} named {name} in {}",
            if command == "exec" {
                "local binary"
            } else {
                "package script or binary"
            },
            dir.display()
        )))
    };
    let jobs = packages.iter().flat_map(|&package| {
        std::iter::once(target)
            .chain(extra.iter().copied().map(Some))
            .map(move |name| (package, name))
    });
    if mode != Some("--parallel") || (packages.len() == 1 && extra.is_empty()) {
        for (package, name) in jobs {
            let code = run(package, name)?;
            if code != 0 {
                return Ok(code);
            }
        }
        return Ok(0);
    }

    // Keep each lifecycle on one worker with inherited stdio. Report failures
    // immediately, then join all workers and return the first failure in plan order.
    thread::scope(|scope| {
        let mut workers = Vec::new();
        for (package, name) in jobs {
            let run = &run;
            workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                let code = match run(package, name) {
                    Ok(code) => code,
                    Err(e) => {
                        eprintln!("tb: {e}");
                        return 1;
                    }
                };
                if code != 0 {
                    let name = name.unwrap();
                    let package = package.unwrap_or(".");
                    eprintln!("tb: {package}:{name} exited with code {code}");
                }
                code
            })?);
        }
        let mut result = 0;
        for worker in workers {
            let code = worker.join().map_err(|_| fail("script worker panicked"))?;
            if result == 0 {
                result = code;
            }
        }
        Ok(result)
    })
}

fn script_path(path: &Path) -> bool {
    path.is_absolute()
        || path.components().count() > 1
        || path.as_os_str().as_encoded_bytes().starts_with(b"./")
        || path.as_os_str().as_encoded_bytes().starts_with(b".\\")
        || path
            .extension()
            .is_some_and(|ext| matches!(ext.to_str(), Some("js" | "mjs" | "ts" | "tsx" | "cjs")))
}

fn run_file(cwd: &Path, file: &Path, args: &[OsString]) -> Result<u8> {
    if !matches!(
        file.extension().and_then(|ext| ext.to_str()),
        Some("js" | "mjs")
    ) {
        return Err(fail(
            "JavaScriptCore accepts .js and .mjs; transpile TypeScript before running it",
        ));
    }
    if let Some(engine) = crate::jsc::library() {
        let file = cwd.join(file).canonicalize()?;
        #[cfg(windows)]
        let file = dunce::simplified(&file);
        if is_module(&file)? {
            return crate::jsc::module(&file, args);
        }
        return crate::jsc::run(&engine, &file, args);
    }
    let name = if cfg!(windows) { "jsc.exe" } else { "jsc" };
    let engine = if let Some(path) = env::var_os("TB_JSC") {
        PathBuf::from(path)
    } else {
        cwd.ancestors()
            .map(|dir| dir.join(".tools/javascriptcore/bun-webkit/bin").join(name))
            .find(|path| path.is_file())
            .unwrap_or_else(|| name.into())
    };
    let mut command = Command::new(engine);
    if file.extension().is_some_and(|ext| ext == "mjs") {
        command.arg("-m");
    }
    command.arg(cwd.join(file));
    if !args.is_empty() {
        command.arg("--").args(args);
    }
    let status = command
        .current_dir(cwd)
        .status()
        .map_err(|e| fail(format!("could not launch JavaScriptCore (set TB_JSC): {e}")))?;
    Ok(exit_status(status))
}

fn bin_dirs(root: &Path, dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::iter::once(dir.join("node_modules/.bin"))
        .chain((dir != root).then(|| root.join("node_modules/.bin")))
}

fn script_env(bins: impl Iterator<Item = PathBuf>) -> Result<OsString> {
    let inherited = env::var_os("PATH").unwrap_or_default();
    Ok(env::join_paths(bins.chain(env::split_paths(&inherited)))?)
}

// Keep the real shell in charge of quoting, pipelines and conditionals. Each
// overlay shadows only its own .bin, so workspace tools still win over root tools.
fn shell_env(root: &Path, dir: &Path) -> Result<(OsString, Vec<tempfile::TempDir>)> {
    let bins = bin_dirs(root, dir);
    let mut shims = Vec::new();
    let mut paths = Vec::new();
    for bin in bins {
        let entries = match fs::read_dir(&bin) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                paths.push(bin);
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let mut overlay = None;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(module) = module_bin(&path, None)? else {
                continue;
            };
            if overlay.is_none() {
                let temp = tempfile::Builder::new().prefix("tb-bin-").tempdir()?;
                paths.push(temp.path().to_owned());
                overlay = Some(temp);
            }
            let shim = overlay.as_ref().unwrap().path().join(entry.file_name());
            write_shim(&shim, &module)?;
        }
        shims.extend(overlay);
        paths.push(bin);
    }
    Ok((script_env(paths.into_iter())?, shims))
}

#[cfg(unix)]
fn write_shim(path: &Path, module: &Path) -> Result<()> {
    use std::io::Write;
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};

    let mut script = b"#!/bin/sh\nexec ".to_vec();
    for (file, suffix) in [
        (env::current_exe()?.as_path(), b" __module ".as_slice()),
        (module, b" \"$@\"\n"),
    ] {
        script.push(b'\'');
        for &byte in file.as_os_str().as_bytes() {
            if byte == b'\'' {
                script.extend_from_slice(b"'\\''");
            } else {
                script.push(byte);
            }
        }
        script.push(b'\'');
        script.extend_from_slice(suffix);
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(path)?
        .write_all(&script)?;
    Ok(())
}

#[cfg(windows)]
fn write_shim(path: &Path, module: &Path) -> Result<()> {
    let exe = env::current_exe()?;
    let quote = |file: &Path| -> Result<String> {
        let file = dunce::simplified(file)
            .to_str()
            .filter(|s| !s.contains(['"', '%', '\r', '\n']))
            .ok_or_else(|| fail("cannot represent path in a Windows command shim"))?;
        Ok(format!("\"{file}\""))
    };
    fs::write(
        path,
        format!(
            "@echo off\r\n{} __module {} %*\r\n",
            quote(&exe)?,
            quote(module)?
        ),
    )?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn shell(body: &str, args: &[OsString]) -> Result<Command> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c");
    if args.is_empty() {
        cmd.arg(body);
    } else {
        cmd.arg(format!("{body} \"$@\"")).arg("tb").args(args);
    }
    Ok(cmd)
}

#[cfg(windows)]
pub(crate) fn shell(body: &str, args: &[OsString]) -> Result<Command> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into()));
    let mut line = body.to_owned();
    for arg in args {
        let arg = arg
            .to_str()
            .filter(|s| !s.contains(['"', '%', '!', '\n', '\r']))
            .ok_or_else(|| fail("unsupported character in Windows shell argument"))?;
        line.push_str(&format!(" \"{arg}\""));
    }
    cmd.args(["/d", "/s", "/c"]).raw_arg(format!("\"{line}\""));
    Ok(cmd)
}

fn exit_status(status: std::process::ExitStatus) -> u8 {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}
