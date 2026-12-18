use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{
    Result, fail,
    install::{self, Backend},
    project::{self, Project},
    scripts,
};

fn initializer(spec: &str) -> Result<String> {
    let (name, version) = install::parse_spec(spec)?;
    let (scope, short) = name.rsplit_once('/').map_or(("", name), |(scope, short)| {
        (&name[..scope.len() + 1], short)
    });
    let prefix = if short.starts_with("create-") {
        ""
    } else {
        "create-"
    };
    let mut package = format!("{scope}{prefix}{short}");
    if let Some(version) = version {
        package.push('@');
        package.push_str(version);
    }
    Ok(package)
}

fn executable(
    modules: &Path,
    manifest: &serde_json::Value,
    name: &str,
    requested: Option<&str>,
) -> Result<(PathBuf, PathBuf)> {
    let paths = |command: &str, value: &serde_json::Value| -> Result<(PathBuf, PathBuf)> {
        let bin = scripts::bin_name(command)?;
        let file = value.as_str().ok_or_else(|| fail("invalid bin path"))?;
        let file = Path::new(file.strip_prefix("./").unwrap_or(file));
        project::check_relative(file)?;
        Ok((
            modules.join(".bin").join(bin),
            modules.join(name).join(file),
        ))
    };
    let short = name.rsplit('/').next().unwrap();
    let bin = manifest
        .get("bin")
        .ok_or_else(|| fail(format!("{name} has no executable")))?;
    if bin.is_string() && requested.is_none_or(|value| value == short) {
        return paths(short, bin);
    }
    if let Some(bins) = bin.as_object() {
        let preferred = requested.unwrap_or(short);
        if let Some(file) = bins.get(preferred) {
            return paths(preferred, file);
        }
        if requested.is_none() && bins.len() == 1 {
            let (command, file) = bins.iter().next().unwrap();
            return paths(command, file);
        }
        return Err(fail(format!(
            "choose a binary from {name} using tb x -p {name} <bin>: {}",
            bins.keys().cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    Err(fail(format!("no matching executable in {name}")))
}

pub fn run(cwd: &Path, create: bool, args: &[OsString]) -> Result<u8> {
    let mut rest = args;
    let mut local_only = false;
    let mut package = None;
    if !create {
        while let Some(flag) = rest.first().and_then(|arg| arg.to_str()) {
            match flag {
                "--no-install" => {
                    local_only = true;
                    rest = &rest[1..];
                }
                "--package" | "-p" => {
                    package = Some(
                        rest.get(1)
                            .and_then(|s| s.to_str())
                            .ok_or_else(|| fail("-p requires a package"))?,
                    );
                    rest = &rest[2..];
                }
                _ => break,
            }
        }
    }
    let command = rest.first().and_then(|s| s.to_str()).ok_or_else(|| {
        fail(if create {
            "usage: tb create <template[@version]> [args]"
        } else {
            "usage: tb x [-p package] <command> [args]"
        })
    })?;
    let init;
    let spec = if create {
        init = initializer(command)?;
        &init
    } else {
        package.unwrap_or(command)
    };
    let (name, version) = install::parse_spec(spec)?;
    let requested = package.map(|_| command);
    let forwarded = &rest[1..];
    if let Some(index) = forwarded
        .iter()
        .position(|arg| arg == "--")
        .filter(|index| *index == 0 || create && *index == 1)
    {
        let mut flags = forwarded.to_vec();
        flags.remove(index);
        return launch(cwd, create, local_only, name, version, requested, &flags);
    }
    launch(cwd, create, local_only, name, version, requested, forwarded)
}

fn launch(
    cwd: &Path,
    create: bool,
    local_only: bool,
    name: &str,
    version: Option<&str>,
    requested: Option<&str>,
    args: &[OsString],
) -> Result<u8> {
    if !create && version.is_none() {
        let filename =
            scripts::bin_name(requested.unwrap_or_else(|| name.rsplit('/').next().unwrap()))?;
        for dir in cwd.ancestors() {
            let modules = dir.join("node_modules");
            let manifest =
                project::read_json::<serde_json::Value>(&modules.join(name).join("package.json"))?;
            if let Some(manifest) = &manifest {
                let (path, entry) = executable(&modules, manifest, name, requested)?;
                return scripts::run_bin(&path, Some(&entry), cwd, dir, args);
            }
            if requested.is_none() && !name.contains('/') {
                let path = modules.join(".bin").join(&filename);
                if path.is_file() {
                    return scripts::run_bin(&path, None, cwd, dir, args);
                }
            }
        }
    }
    if local_only {
        return Err(fail(format!(
            "{name} is not available locally; --no-install forbids downloading"
        )));
    }

    // Materialize a private copy, never run a tool inside the shared package cache.
    let temp = tempfile::Builder::new().prefix("tb-x-").tempdir()?;
    let mut project = Project::tool(temp.path(), name, version.unwrap_or("latest"));
    install::apply(&mut project, None, &[], false, Backend::Copy, false)?;
    let modules = temp.path().join("node_modules");
    let manifest = project::read_json(&modules.join(name).join("package.json"))?
        .ok_or_else(|| fail(format!("missing package manifest for {name}")))?;
    let (path, entry) = executable(&modules, &manifest, name, requested)?;
    scripts::run_bin(&path, Some(&entry), cwd, temp.path(), args)
}
