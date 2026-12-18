use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::Path,
};

use serde_json::{Map, Value, json};

use crate::{
    Result, fail,
    install::{direct, slot, split_slot},
    npm,
    project::{self, Project},
    registry::Registry,
};

type Packages = Map<String, Value>;
const FIELDS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
];

pub fn run(cwd: &Path, command: &str, args: &[OsString]) -> Result<u8> {
    let mut args = args.iter();
    let mut names = Vec::new();
    let mut workspace = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| fail("package arguments must be UTF-8"))?;
        match arg {
            "-w" | "--workspace" if command == "outdated" && workspace.is_none() => {
                workspace = Some(
                    args.next()
                        .and_then(|s| s.to_str())
                        .ok_or_else(|| fail("outdated: -w requires a workspace"))?,
                );
            }
            "--json" if command == "audit" && !json => json = true,
            _ if command == "audit" => return Err(fail("usage: tb audit [--json]")),
            _ if arg.starts_with('-') => {
                return Err(fail(format!("unexpected {command} option: {arg}")));
            }
            _ => {
                project::check_name(arg)?;
                names.push(arg);
            }
        }
    }
    if command == "why" && names.len() != 1 {
        return Err(fail("usage: tb why <package>"));
    }

    let project = Project::open(cwd)?;
    let npm_lock = project.root.join("package-lock.json");
    let managed = npm_lock.try_exists()?;
    if command == "outdated" {
        let selected = project.selection(workspace)?;
        if managed || npm::configured(&project.root) {
            let mut cmd = npm::command(&project.root);
            cmd.arg("outdated").args(names);
            if let Some(name) = selected {
                cmd.arg("--workspace").arg(name);
            }
            return npm::status(&mut cmd);
        }
        return outdated(&project, selected.as_deref(), &names);
    }
    if command == "audit" && managed {
        return audit(&project.root, json);
    }

    let path = if managed {
        npm_lock
    } else {
        project.root.join("tb.lock")
    };
    let mut lock: Value = project::read_json(&path)?
        .ok_or_else(|| fail("no tb.lock or package-lock.json; run tb i first"))?;
    if managed && !matches!(lock["lockfileVersion"].as_u64(), Some(2 | 3)) {
        return Err(fail("why requires a version 2 or 3 package-lock.json"));
    }
    let packages = lock
        .get_mut("packages")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| fail(format!("missing packages in {}", path.display())))?;
    if managed {
        packages.entry("").or_insert(project.manifest);
    } else {
        snapshot(packages, project)?;
    }
    if command == "why" {
        return why(packages, names[0]);
    }

    let temp = tempfile::Builder::new().prefix("tb-audit-").tempdir()?;
    let root = temp.path();
    // npm reads project config relative to its working directory. Preserve
    // registry routing without replacing the user's separate login config.
    let config = path.with_file_name(".npmrc");
    if config.try_exists()? {
        let mut copy = tempfile::NamedTempFile::new_in(root)?;
        std::io::copy(&mut fs::File::open(config)?, copy.as_file_mut())?;
        copy.persist(root.join(".npmrc"))?;
    }
    for (path, manifest) in packages.iter_mut() {
        if !path.is_empty() && split_slot(path).is_some() {
            continue;
        }
        if !path.is_empty() {
            project::check_relative(Path::new(path))?;
            fs::create_dir_all(root.join(path))?;
        }
        // npm understands workspace links but not the workspace: protocol.
        for field in FIELDS {
            if let Some(deps) = manifest.get_mut(field).and_then(Value::as_object_mut) {
                for spec in deps.values_mut() {
                    if let Some(range) = spec.as_str().and_then(|s| s.strip_prefix("workspace:")) {
                        *spec = match range {
                            "^" | "~" => "*".into(),
                            _ => range.into(),
                        };
                    }
                }
            }
        }
        project::write_json(&root.join(path).join("package.json"), manifest)?;
    }
    let mut snapshot = json!({"lockfileVersion": 3, "requires": true});
    snapshot["packages"] = lock["packages"].take();
    project::write_json(&root.join("package-lock.json"), &snapshot)?;
    audit(root, json)
}

fn audit(root: &Path, json: bool) -> Result<u8> {
    let mut cmd = npm::command(root);
    cmd.args(["audit", "--package-lock-only"]);
    if json {
        cmd.arg("--json");
    }
    npm::status(&mut cmd)
}

// Both lock formats index packages by installation path. Reuse the native
// package metadata in place; only the dist fields and workspace links differ.
fn snapshot(packages: &mut Packages, project: Project) -> Result<()> {
    for (path, entry) in packages.iter_mut() {
        let (_, name) = split_slot(path).ok_or_else(|| fail("invalid package path in tb.lock"))?;
        project::check_name(name)?;
        project::check_relative(Path::new(path))?;
        let data = entry
            .get_mut("package")
            .and_then(Value::as_object_mut)
            .filter(|p| p.get("version").is_some_and(Value::is_string))
            .ok_or_else(|| fail(format!("invalid package in tb.lock: {path}")))?;
        if let Some(Value::Object(mut dist)) = data.remove("dist") {
            if let Some(tarball) = dist.remove("tarball") {
                data.insert("resolved".into(), tarball);
            }
            if let Some(integrity) = dist.remove("integrity") {
                data.insert("integrity".into(), integrity);
            }
        }
        *entry = Value::Object(std::mem::take(data));
    }
    packages.insert(String::new(), project.manifest);
    for (name, workspace) in project.workspaces {
        packages.insert(
            slot("", &name),
            json!({"link": true, "resolved": workspace.path}),
        );
        packages.insert(workspace.path, workspace.manifest);
    }
    Ok(())
}

// A hoisted package can satisfy many requests. Resolve each edge against its
// nearest node_modules, not just the directory containing the locked package.
fn locate(packages: &Packages, mut owner: &str, name: &str) -> Option<String> {
    loop {
        let path = slot(owner, name);
        if packages.contains_key(&path) {
            return Some(path);
        }
        if owner.is_empty() {
            return None;
        }
        owner = split_slot(owner).map_or("", |(parent, _)| parent);
    }
}

fn why(packages: &Packages, name: &str) -> Result<u8> {
    let mut pending = Vec::new();
    let mut incoming = BTreeMap::<String, Vec<_>>::new();
    for (path, package) in packages {
        let slot = split_slot(path);
        if slot.is_some_and(|(_, installed)| installed == name)
            || !path.is_empty() && package["name"] == name
        {
            pending.push(path.as_str());
        }
        if package["link"] == true {
            if let Some(target) = package["resolved"].as_str() {
                incoming
                    .entry(target.into())
                    .or_default()
                    .push((path.as_str(), "link", ""));
            }
            continue;
        }
        for field in FIELDS {
            let Some(deps) = package[field].as_object() else {
                continue;
            };
            let owner = match (field, slot) {
                ("peerDependencies", Some((parent, _))) => parent,
                _ => path.as_str(),
            };
            for (dep, spec) in deps {
                if let Some(target) = locate(packages, owner, dep) {
                    incoming.entry(target).or_default().push((
                        path.as_str(),
                        field,
                        spec.as_str().unwrap_or(""),
                    ));
                }
            }
        }
    }
    if pending.is_empty() {
        return Err(fail(format!("{name} is not in the dependency graph")));
    }
    let label = |path: &str| {
        let package = &packages[path];
        let name = package["name"]
            .as_str()
            .or_else(|| split_slot(path).map(|(_, name)| name))
            .unwrap_or("project");
        let path = if path.is_empty() { "root" } else { path };
        match package["version"].as_str() {
            Some(version) => format!("{name}@{version} ({path})"),
            None => format!("{name} ({path})"),
        }
    };
    let mut seen = BTreeSet::new();
    while let Some(path) = pending.pop() {
        if !seen.insert(path) {
            continue;
        }
        println!("{}", label(path));
        if let Some(reasons) = incoming.remove(path) {
            for (owner, field, spec) in reasons {
                if field == "link" {
                    println!("  linked from {}", label(owner));
                } else {
                    println!("  {field} {spec} from {}", label(owner));
                }
                if !owner.is_empty() && incoming.contains_key(owner) {
                    pending.push(owner);
                }
            }
        }
    }
    Ok(0)
}

fn outdated(project: &Project, selected: Option<&str>, names: &[&str]) -> Result<u8> {
    let (manifest, owner) = match selected {
        Some(name) => {
            let workspace = &project.workspaces[name];
            (&workspace.manifest, workspace.path.as_str())
        }
        None => (&project.manifest, ""),
    };
    let requests = direct(manifest)?;
    for &name in names {
        if !requests.contains_key(name) {
            return Err(fail(format!("{name} is not a direct dependency")));
        }
    }
    let lock: Value = project::read_json(&project.root.join("tb.lock"))?
        .ok_or_else(|| fail("no tb.lock; run tb i first"))?;
    let packages = lock["packages"]
        .as_object()
        .ok_or_else(|| fail("missing packages in tb.lock"))?;
    let mut registry = Registry::new(true)?;
    let mut found = false;
    for (name, (spec, _)) in requests {
        if !names.is_empty() && !names.contains(&name.as_str()) {
            continue;
        }
        let path = locate(packages, owner, &name);
        if path.is_none() && project.workspaces.contains_key(&name) {
            continue;
        }
        let current = path
            .as_deref()
            .and_then(|p| packages[p]["package"]["version"].as_str())
            .unwrap_or("MISSING");
        let wanted = registry.resolve(&name, &spec)?.version;
        let latest = registry.resolve(&name, "latest")?.version;
        if current != wanted || current != latest {
            if !found {
                println!("Package\tCurrent\tWanted\tLatest");
                found = true;
            }
            println!("{name}\t{current}\t{wanted}\t{latest}");
        }
    }
    Ok(u8::from(found))
}
