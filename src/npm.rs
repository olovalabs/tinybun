use std::{env, path::Path, process::Command};

use crate::{Result, fail, project::Project};

pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" });
    cmd.current_dir(cwd)
        .env("npm_config_ignore_scripts", "true")
        .env("npm_config_update_notifier", "false");
    if let Some(registry) = env::var_os("TB_REGISTRY") {
        cmd.env("npm_config_registry", registry);
    }
    cmd
}

pub fn status(cmd: &mut Command) -> Result<u8> {
    let status = cmd.status().map_err(|e| {
        fail(format!(
            "could not launch npm; install npm and put it on PATH: {e}"
        ))
    })?;
    Ok(status
        .code()
        .and_then(|c| u8::try_from(c).ok())
        .unwrap_or(1))
}

pub fn configured(root: &Path) -> bool {
    root.join(".npmrc").is_file()
        || env::var_os("npm_config_userconfig")
            .or_else(|| env::var_os("NPM_CONFIG_USERCONFIG"))
            .map(std::path::PathBuf::from)
            .or_else(|| env::home_dir().map(|p| p.join(".npmrc")))
            .is_some_and(|path| path.is_file())
}

fn external(spec: &str) -> bool {
    spec.starts_with('.')
        || spec.starts_with('/')
        || spec.starts_with('~') && spec.contains('/')
        || spec.contains(':') && !spec.starts_with("workspace:")
        || spec.contains('/') && !spec.starts_with('@')
        || spec.ends_with(".tgz")
}

pub fn required(project: &Project, packages: &[&str]) -> bool {
    let root = &project.root;
    root.join("package-lock.json").is_file()
        || root.join("npm-shrinkwrap.json").is_file()
        || configured(root)
        || packages.iter().any(|p| external(p))
        || project.manifest["overrides"].as_object().is_some_and(|o| {
            o.iter().any(|(name, value)| {
                !value.is_string()
                    || value
                        .as_str()
                        .is_some_and(|s| s.starts_with('$') || external(s))
                    || crate::project::check_name(name).is_err()
            })
        })
        || std::iter::once(&project.manifest)
            .chain(project.workspaces.values().map(|w| &w.manifest))
            .any(|m| {
                ["dependencies", "devDependencies", "optionalDependencies"]
                    .iter()
                    .any(|k| {
                        m[*k].as_object().is_some_and(|deps| {
                            deps.values().filter_map(|v| v.as_str()).any(external)
                        })
                    })
            })
}

pub fn install(
    cwd: &Path,
    project: &Project,
    action: &str,
    args: &[std::ffi::OsString],
) -> Result<u8> {
    if action != "ls" && project.root.join("node_modules/.tb-hardlink").exists() {
        return Err(fail(
            "npm requires an isolated node_modules; move aside the shared node_modules directory before switching to npm",
        ));
    }
    let frozen = args
        .iter()
        .any(|arg| arg == "--frozen" || arg == "--frozen-lockfile");
    let mut cmd = command(cwd);
    cmd.arg(if frozen { "ci" } else { action });
    for arg in args {
        if arg == "--frozen" || arg == "--frozen-lockfile" {
            continue;
        }
        if arg == "--backend" {
            return Err(fail("--backend only applies to native tb.lock installs"));
        }
        cmd.arg(arg);
    }
    let code = status(cmd.args([
        "--ignore-scripts",
        "--no-fund",
        "--no-audit",
        "--package-lock=true",
    ]))?;
    if code == 0 && action != "ls" {
        crate::trust::after_install(&Project::open(cwd)?)?;
    }
    Ok(code)
}
