use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
};

use crate::{
    Result, fail, npm,
    project::{self, Project},
};

pub fn run(cwd: &Path, command: &str, args: &[OsString]) -> Result<u8> {
    match command {
        "i" | "install" | "add" | "rm" | "remove" => global(cwd, command, args),
        "bin" if args.len() == 1 && (args[0] == "-g" || args[0] == "--global") => {
            with_prefix(cwd, |mut prefix| {
                if !cfg!(windows) {
                    prefix.push("bin");
                }
                println!("{}", prefix.display());
                Ok(0)
            })
        }
        "link" | "unlink" => link(cwd, command == "link", args),
        "pack" => pack(cwd, args),
        _ => Err(fail("invalid global command; see tb --help")),
    }
}

fn global(cwd: &Path, command: &str, args: &[OsString]) -> Result<u8> {
    let remove = matches!(command, "rm" | "remove");
    let mut cmd = npm::command(cwd);
    cmd.arg(if remove { "uninstall" } else { "install" })
        .args(["--global", "--ignore-scripts"]);
    let mut global = false;
    let mut package = false;
    for arg in args {
        match arg.to_str() {
            Some("-g" | "--global") if !global => global = true,
            Some("--offline" | "--dry-run") => {
                cmd.arg(arg);
            }
            Some(spec) if !spec.trim().is_empty() && !spec.starts_with('-') => {
                if remove && project::check_name(spec).is_err() {
                    return Err(fail("global removal requires package names"));
                }
                package = true;
                cmd.arg(arg);
            }
            _ => return Err(fail("invalid global package argument; see tb --help")),
        }
    }
    if !global || !package {
        return Err(fail("use -g once with one or more packages"));
    }
    npm::status(&mut cmd)
}

// npm removed `npm bin` in v9. Its configured global prefix also locates linked packages.
fn with_prefix(cwd: &Path, run: impl FnOnce(PathBuf) -> Result<u8>) -> Result<u8> {
    let output = npm::command(cwd)
        .args(["prefix", "--global"])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| fail(format!("could not run npm: {e}")))?;
    if !output.status.success() {
        return Ok(output
            .status
            .code()
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(1));
    }
    let prefix = std::str::from_utf8(&output.stdout)?.trim_end_matches(['\r', '\n']);
    if !Path::new(prefix).is_absolute() || prefix.contains(['\r', '\n']) {
        return Err(fail("npm did not return an absolute global prefix"));
    }
    run(prefix.into())
}

fn link(cwd: &Path, register: bool, args: &[OsString]) -> Result<u8> {
    let requested = match args {
        [] => None,
        [arg] => Some(
            arg.to_str()
                .filter(|s| !s.starts_with('-') && project::check_name(s).is_ok())
                .ok_or_else(|| fail("expected a package name to link or unlink"))?,
        ),
        _ => return Err(fail("usage: tb link [name] or tb unlink [name]")),
    };
    let mut cmd = npm::command(cwd);
    cmd.arg(if register { "link" } else { "unlink" }).args([
        "--ignore-scripts",
        "--no-save",
        "--no-package-lock",
    ]);
    if register && requested.is_none() {
        return npm::status(cmd.arg("--no-global"));
    }

    let project = Project::open(cwd)?;
    let selected = project.selection(None)?;
    let (manifest, dir) = project.target(selected.as_deref());
    if let Some(name) = requested {
        cmd.args(["--no-global", "--", name]);
        if !register {
            // npm unlink is an alias for uninstall: don't remove an ordinary dependency.
            let linked = |base: &Path| base.join("node_modules").join(name).is_symlink();
            if !linked(&dir) && (selected.is_none() || !linked(&project.root)) {
                return Err(fail("package is not linked locally"));
            }
            return npm::status(&mut cmd);
        }
    }
    with_prefix(cwd, |mut prefix| {
        let name = match requested {
            Some(name) => name,
            None => manifest["name"]
                .as_str()
                .filter(|s| project::check_name(s).is_ok())
                .ok_or_else(|| fail("package.json has no valid package name"))?,
        };
        if !cfg!(windows) {
            prefix.push("lib");
        }
        let entry = prefix.join("node_modules").join(name);
        // npm link otherwise installs a missing package from the registry.
        if !entry.is_symlink() || !entry.try_exists()? {
            return Err(fail(
                "package is not registered; run tb link in its directory",
            ));
        }
        if !register {
            if entry.canonicalize()? != dir.canonicalize()? {
                return Err(fail("global link belongs to a different directory"));
            }
            cmd.args(["--global", "--", name]);
        }
        npm::status(&mut cmd)
    })
}

fn pack(cwd: &Path, args: &[OsString]) -> Result<u8> {
    let mut cmd = npm::command(cwd);
    cmd.args(["pack", "--ignore-scripts"]);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| fail("expected a UTF-8 option"))?;
        let (key, value) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        match key {
            "--dry-run" | "--json" | "--offline" | "--workspaces" if value.is_none() => {
                cmd.arg(key);
            }
            "-w" | "--workspace" | "--pack-destination" => {
                let value = value
                    .or_else(|| args.next()?.to_str())
                    .filter(|s| !s.is_empty() && !s.starts_with('-'))
                    .ok_or_else(|| fail(format!("{key} requires a value")))?;
                cmd.args([key, value]);
            }
            _ => return Err(fail("unsupported pack argument")),
        }
    }
    npm::status(&mut cmd)
}
