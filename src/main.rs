mod distribution;
mod insights;
mod install;
mod jsc;
mod npm;
mod pm;
mod project;
mod registry;
mod scripts;
mod tools;
mod trust;

use std::{env, io, process::ExitCode};

pub type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

fn fail(message: impl Into<String>) -> Box<dyn std::error::Error> {
    io::Error::other(message.into()).into()
}

const HELP: &str = "TinyBun (tb)

Start a project
  tb init [name] [-y]                       Write package.json
  tb create vite@latest app --template react Run an npm create-<template> initializer

Manage dependencies
  tb i [packages...]                        Install dependencies or add packages
  tb add <packages...> [-D] [-w name]       Add dependencies (-D for development)
  tb rm <packages...> [-w name]             Remove dependencies
  tb update [package]                       Refresh locked versions within ranges
  tb ci                                     Frozen install (tb.lock or package-lock.json)
  tb add -g <pkg> | tb remove -g <pkg>      Manage global packages using npm
  tb bin -g                                 Show global executable directory
  tb outdated [packages...]                 Compare installed, wanted and latest versions
  tb why <package>                          Explain a dependency
  tb audit [--json]                         Check advisories using npm
  tb dedupe                                 Consolidate compatible duplicates
  tb link [name] | tb unlink [name]         Register or consume a local package using npm
  tb pack                                   Create a package archive using npm
  tb pm untrusted                           List blocked dependency install scripts
  tb pm trust <names...> | --all            Approve and run dependency install scripts
  tb pm cache rm                            Clear tb metadata and package caches (breaks linked installs)
  tb pm ls [--all]                          Show direct or all locked dependencies
  tb pm bin | tb pm cache                   Print executable or cache directory
  tb info <package[@version]>               Show registry version and dependencies

Run code
  tb run                                    List package scripts
  tb run <script> [args...]                 Run a script or local binary
  tb dev | tb build | tb start | tb test    Shortcuts for package scripts
  tb run build -w web                       Select one workspace
  tb run build --workspaces --if-present    Run across workspaces, skip missing scripts
  tb run --filter 'web-*' test              Select workspace names or paths by glob
  tb run --parallel dev                     Run across workspaces concurrently
  tb run --sequential lint test             Run scripts in order, stop on failure
  tb exec <bin> [args...]                   Run an installed binary only
  tb x <package[@version]> [args...]        Run locally or fetch into a temporary project
  tb x -p typescript tsc --version          Choose a package's executable
  tb ./file.js                              Run JavaScript with JSC, including Bun.serve HTTP
  tb -e <code> | tb -p <expression>         Evaluate JavaScript or print a result
  tb ./file.mjs                             Run ES modules with TinyBun's JSC loader

Options
  --backend copyfile|hardlink|linked        Copy by default. Shared files must not be edited.
                                            Keep the cache for linked installs.
  --offline                                 Use cached packages only during install
  --frozen-lockfile                         Require a matching lockfile
  --cwd <dir>                               Change directory before running a command
  --version, -v                             Print version

TB_JSC_LIBRARY selects a JavaScriptCore library. TB_JSC sets the fallback shell.
Without an installed library, .js also uses the shell.
npm lockfiles, .npmrc, Git and local dependencies use npm and its separate cache.
Dependency install scripts are blocked unless trusted. Trust only code you have reviewed.
create and x execute third-party code. Use tb x --no-install to disallow downloads.
Node-based tools such as Vite require Node on PATH. Use -- before ambiguous script flags.";

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("tb: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<u8> {
    let mut args = env::args_os().skip(1);
    let mut command = args.next().unwrap_or_else(|| "help".into());
    if command == "--cwd" {
        let path = args
            .next()
            .ok_or_else(|| fail("--cwd requires a directory"))?;
        env::set_current_dir(path)?;
        command = args.next().unwrap_or_else(|| "help".into());
    }
    let command = command
        .to_str()
        .ok_or_else(|| fail("command must be UTF-8"))?;
    match command {
        "help" | "-h" | "--help" => {
            println!("{HELP}");
            return Ok(0);
        }
        "version" | "-v" | "-V" | "--version" => {
            println!("tb {}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        "__module" => {
            let file = args
                .next()
                .ok_or_else(|| fail("missing module entry point"))?;
            return jsc::module(std::path::Path::new(&file), &args.collect::<Vec<_>>());
        }
        "publish" => return Err(fail("publishing is not a tb command; use npm publish")),
        "-e" | "--eval" | "-p" | "--print" => {
            let code = args
                .next()
                .and_then(|s| s.into_string().ok())
                .ok_or_else(|| fail("expected JavaScript source"))?;
            return jsc::eval(
                &code,
                matches!(command, "-p" | "--print"),
                &args.collect::<Vec<_>>(),
            );
        }
        _ if command.starts_with('-') => {
            return Err(fail(format!("unknown option {command}; see tb --help")));
        }
        _ => (),
    }
    let cwd = env::current_dir()?.canonicalize()?;
    #[cfg(windows)]
    let cwd = dunce::simplified(&cwd).to_owned();
    let args = args.collect::<Vec<_>>();
    match command {
        "create" | "x" => tools::run(&cwd, command == "create", &args),
        "why" | "audit" | "outdated" => insights::run(&cwd, command, &args),
        "pack" | "link" | "unlink" => distribution::run(&cwd, command, &args),
        "add" | "i" | "install" | "rm" | "remove" | "bin"
            if args.iter().any(|a| a == "-g" || a == "--global") =>
        {
            distribution::run(&cwd, command, &args)
        }
        "init" | "install" | "i" | "add" | "remove" | "rm" | "ci" | "update" | "pm" | "ls"
        | "dedupe" | "info" | "bin" => pm::run(&cwd, command, &args),
        _ => scripts::execute(&cwd, command, &args),
    }
}
