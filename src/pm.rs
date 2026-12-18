use std::{ffi::OsString, path::Path};

use crate::{
    Result, fail,
    install::{self, Backend, Edit},
    project::{self, Project},
    registry::Registry,
};

pub fn run(cwd: &Path, command: &str, args: &[OsString]) -> Result<u8> {
    let mut args = args.iter();
    let command = if command == "pm" {
        match args.next().and_then(|s| s.to_str()) {
            Some(name @ ("trust" | "untrusted")) => {
                return crate::trust::command(&Project::open(cwd)?, name, args.as_slice());
            }
            Some(name @ ("ls" | "bin" | "cache")) => name,
            _ => return Err(fail("usage: tb pm <ls|bin|cache|trust|untrusted>")),
        }
    } else {
        command
    };
    let raw = args.as_slice();
    let mut offline = false;
    let mut dev = false;
    let mut frozen = command == "ci";
    let mut workspace = None;
    let mut backend = None;
    let mut all = false;
    let mut packages = Vec::new();
    while let Some(arg) = args.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| fail("package arguments must be UTF-8"))?;
        let mut value = || {
            args.next()
                .and_then(|v| v.to_str())
                .ok_or_else(|| fail(format!("{command}: {arg} requires a value")))
        };
        match arg {
            "-w" | "--workspace" if workspace.is_none() => workspace = Some(value()?),
            "-D" | "--dev" | "--save-dev" => dev = true,
            "--frozen" | "--frozen-lockfile" => frozen = true,
            "--backend" if backend.is_none() => backend = Some(Backend::parse(Some(value()?))?),
            "--all" => all = true,
            "--offline"
                if matches!(command, "i" | "install" | "add" | "ci" | "dedupe" | "info") =>
            {
                offline = true
            }
            "-y" | "--yes" if command == "init" => (),
            arg if arg.starts_with('-') => {
                return Err(fail(format!("unexpected {command} option: {arg}")));
            }
            arg => packages.push(arg),
        }
    }
    let add = matches!(command, "i" | "install" | "add");
    if dev && (!add || packages.is_empty()) {
        return Err(fail("-D requires a package to add"));
    }
    if frozen && (!(add || command == "ci") || !packages.is_empty()) {
        return Err(fail("use --frozen without a package"));
    }
    if backend.is_some() && !(add || matches!(command, "ci" | "update" | "rm" | "remove")) {
        return Err(fail("--backend is an install option"));
    }
    if all && command != "ls" {
        return Err(fail("--all is a list option"));
    }
    if workspace.is_some()
        && (matches!(command, "init" | "update" | "info" | "cache" | "ci") || all)
    {
        return Err(fail("this command does not take -w"));
    }
    match command {
        "init" if packages.len() <= 1 => {
            project::init(cwd, packages.first().copied())?;
            return Ok(0);
        }
        "cache" if packages == ["rm"] => {
            let registry = Registry::new(false)?;
            for folder in ["metadata", "packages", "packages-hardlink"] {
                let dir = registry.cache_dir().join(folder);
                if dir.is_symlink() || !dir.is_dir() {
                    continue;
                }
                for item in std::fs::read_dir(&dir)? {
                    let item = item?;
                    let key = item.file_name();
                    let key = key.as_encoded_bytes();
                    if key.len() == 128
                        && key.iter().all(u8::is_ascii_hexdigit)
                        && item.file_type()?.is_dir()
                    {
                        std::fs::remove_dir_all(item.path())?;
                    }
                }
            }
            println!("Cleared tb cache at {}", registry.cache_dir().display());
            return Ok(0);
        }
        "cache" if packages.is_empty() => {
            println!("{}", Registry::new(false)?.cache_dir().display());
            return Ok(0);
        }
        "info" if packages.len() == 1 => {
            let (name, spec) = install::parse_spec(packages[0])?;
            let root = Project::open(cwd).ok();
            if crate::npm::configured(root.as_ref().map_or(cwd, |p| &p.root)) {
                return crate::npm::status(crate::npm::command(cwd).arg("view").args(raw));
            }
            let mut registry = Registry::new(false)?;
            registry.set_offline(offline);
            let package = registry.resolve(name, spec.unwrap_or("latest"))?;
            println!("{name}@{}\n{}", package.version, package.dist.tarball);
            for (dep, spec) in package.dependencies {
                println!("  {dep} {spec}");
            }
            return Ok(0);
        }
        "init" | "cache" | "info" => {
            return Err(fail(format!(
                "invalid arguments to {command}; see tb --help"
            )));
        }
        _ => (),
    }
    let mut project = Project::open(cwd)?;
    let selected = project.selection(workspace)?;
    let selected = selected.as_deref();
    if matches!(command, "rm" | "remove" | "add") && packages.is_empty() {
        return Err(fail(format!("tb {command} requires a package")));
    }
    if matches!(command, "ls" | "ci" | "dedupe") && !packages.is_empty() {
        return Err(fail(format!("tb {command} takes no package arguments")));
    }
    if command != "bin" && crate::npm::required(&project, &packages) {
        return crate::npm::install(cwd, &project, command, raw);
    }
    let edits: Vec<_> = match command {
        "ls" if packages.is_empty() => {
            install::list(&project, selected, all)?;
            return Ok(0);
        }
        "bin" if packages.is_empty() => {
            println!(
                "{}",
                project
                    .target(selected)
                    .1
                    .join("node_modules/.bin")
                    .display()
            );
            return Ok(0);
        }
        "i" | "install" | "add" | "ci" | "dedupe" => packages
            .into_iter()
            .map(|spec| Edit::Add(spec, dev))
            .collect(),
        "remove" | "rm" if !packages.is_empty() => packages.into_iter().map(Edit::Remove).collect(),
        "update" if packages.len() <= 1 => {
            let package = packages.first().copied();
            if let Some(name) = package {
                project::check_name(name)?;
            }
            vec![Edit::Update(package)]
        }
        _ => {
            return Err(fail(format!(
                "invalid arguments to {command}; see tb --help"
            )));
        }
    };
    let (placed, reused) = install::apply(
        &mut project,
        selected,
        &edits,
        frozen,
        backend.unwrap_or_default(),
        offline,
    )?;
    crate::trust::after_install(&project)?;
    println!(
        "{placed} installed, {reused} already present ({} workspaces)",
        project.workspaces.len()
    );
    Ok(0)
}
