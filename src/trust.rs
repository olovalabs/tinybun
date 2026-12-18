use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde_json::Value;
use sha2::{Digest, Sha512};

use crate::{
    Result, fail,
    project::{Project, check_name, read_json, write_json},
    scripts,
};

const EVENTS: [&str; 3] = ["preinstall", "install", "postinstall"];
const COPY_FIRST: &str =
    "cannot run lifecycle scripts on shared packages; run tb i --backend copyfile first";

struct Package {
    dir: PathBuf,
    name: String,
    version: String,
    hooks: Vec<(&'static str, String)>,
}

fn approved(manifest: &Value) -> Result<Vec<&str>> {
    let Some(names) = manifest.get("trustedDependencies") else {
        return Ok(Vec::new());
    };
    let invalid = || fail("trustedDependencies must be an array of package names");
    names
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|name| {
            let name = name.as_str().ok_or_else(invalid)?;
            check_name(name)?;
            Ok(name)
        })
        .collect()
}

pub fn after_install(project: &Project) -> Result<()> {
    let names = approved(&project.manifest)?;
    if !names.is_empty() {
        for package in installed(project, &names, true)? {
            package.run(&project.root)?;
        }
    }
    Ok(())
}

pub fn command(project: &Project, action: &str, args: &[OsString]) -> Result<u8> {
    let mut names = Vec::new();
    match action {
        "untrusted" if args.is_empty() => (),
        "untrusted" => return Err(fail("usage: tb pm untrusted")),
        "trust" if args.len() == 1 && args[0] == "--all" => (),
        "trust" if !args.is_empty() => {
            for arg in args {
                let name = arg
                    .to_str()
                    .filter(|s| !s.starts_with('-'))
                    .ok_or_else(|| fail("usage: tb pm trust <packages...> | --all"))?;
                check_name(name)?;
                names.push(name);
            }
        }
        _ => return Err(fail("usage: tb pm trust <packages...> | --all")),
    }
    let trusted = approved(&project.manifest)?;
    let packages = installed(project, &names, action == "trust")?;
    if action == "untrusted" {
        let mut found = false;
        for package in packages {
            if !trusted.contains(&package.name.as_str()) {
                found = true;
                print!(
                    "{}@{} {}:",
                    package.name,
                    package.version,
                    package.dir.strip_prefix(&project.root)?.display()
                );
                for (event, _) in package.hooks {
                    print!(" {event}");
                }
                println!();
            }
        }
        if !found {
            println!("No untrusted lifecycle scripts");
        }
        return Ok(0);
    }
    for name in names {
        if !packages.iter().any(|p| p.name == name) {
            return Err(fail(format!("no installed lifecycle scripts for {name}")));
        }
    }
    for package in &packages {
        package.run(&project.root)?;
    }
    if packages.iter().any(|p| !trusted.contains(&p.name.as_str())) {
        // Hooks may have edited package.json. Merge only after all have succeeded.
        let path = project.root.join("package.json");
        let mut manifest = read_json::<Value>(&path)?
            .filter(Value::is_object)
            .ok_or_else(|| fail("expected a root package.json object"))?;
        let mut trusted = approved(&manifest)?;
        for package in &packages {
            if !trusted.contains(&package.name.as_str()) {
                trusted.push(&package.name);
            }
        }
        manifest["trustedDependencies"] = Value::from(trusted);
        write_json(&path, &manifest)?;
    }
    Ok(0)
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        #[cfg(windows)]
        Ok(m) if std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0 => Ok(None),
        Ok(m) => Ok((!m.is_symlink()).then_some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn real_dir(root: &Path, relative: &Path) -> Result<Option<PathBuf>> {
    let mut dir = root.to_path_buf();
    for component in relative {
        dir.push(component);
        if !metadata(&dir)?.is_some_and(|m| m.is_dir()) {
            return Ok(None);
        }
    }
    Ok(Some(dir))
}

fn installed(project: &Project, names: &[&str], execute: bool) -> Result<Vec<Package>> {
    let mut packages = Vec::new();
    let mut visit = |owner: &Path| -> Result<()> {
        let modules = owner.join("node_modules");
        if metadata(&modules)?.is_some_and(|m| m.is_dir()) {
            // The installer marks the whole tree before publishing any shared files.
            if modules.join(".tb-hardlink").try_exists()? {
                if execute {
                    return Err(fail(COPY_FIRST));
                }
                eprintln!(
                    "Linked packages are skipped; run tb i --backend copyfile to inspect them"
                );
            }
            scan(&modules, None, names, &mut packages)?;
        }
        Ok(())
    };
    visit(&project.root)?;
    for workspace in project.workspaces.values() {
        if let Some(dir) = real_dir(&project.root, Path::new(&workspace.path))? {
            visit(&dir)?;
        }
    }
    // Descendants sort after their parents, so run in reverse path order.
    packages.sort_unstable_by(|a, b| b.dir.cmp(&a.dir));
    Ok(packages)
}

fn scan(
    modules: &Path,
    scope: Option<&str>,
    names: &[&str],
    packages: &mut Vec<Package>,
) -> Result<()> {
    for entry in fs::read_dir(modules)? {
        let entry = entry?;
        let Ok(part) = entry.file_name().into_string() else {
            continue;
        };
        if part.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        if !metadata(&dir)?.is_some_and(|m| m.is_dir()) {
            continue;
        }
        let name = if let Some(scope) = scope {
            format!("{scope}/{part}")
        } else if part.starts_with('@') {
            scan(&dir, Some(&part), names, packages)?;
            continue;
        } else {
            part
        };
        if check_name(&name).is_err() {
            continue;
        }
        let nested = dir.join("node_modules");
        if metadata(&nested)?.is_some_and(|m| m.is_dir()) {
            scan(&nested, None, names, packages)?;
        }
        if !names.is_empty() && !names.contains(&name.as_str()) {
            continue;
        }
        let path = dir.join("package.json");
        if !metadata(&path)?.is_some_and(|m| m.is_file()) {
            continue;
        }
        let Some(mut manifest) = read_json::<Value>(&path)? else {
            continue;
        };
        // A different package cannot opt itself into a trusted name.
        if manifest["name"].as_str() != Some(&name) {
            continue;
        }
        let Some(scripts) = manifest.get_mut("scripts").and_then(Value::as_object_mut) else {
            continue;
        };
        let mut hooks = Vec::new();
        for event in EVENTS {
            if let Some(Value::String(body)) = scripts.remove(event)
                && !body.trim().is_empty()
            {
                hooks.push((event, body));
            }
        }
        if !hooks.is_empty() {
            packages.push(Package {
                dir,
                name,
                version: manifest["version"].as_str().unwrap_or_default().to_owned(),
                hooks,
            });
        }
    }
    Ok(())
}

// Also guard unmanaged hardlinks in npm trees without TinyBun's shared marker.
fn check_links(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
            continue;
        }
        if meta.is_file() {
            #[cfg(unix)]
            let shared = std::os::unix::fs::MetadataExt::nlink(&meta) > 1;
            #[cfg(windows)]
            let shared = hardlinked(&entry.path())?;
            if shared {
                return Err(fail(COPY_FIRST));
            }
        } else if meta.is_dir() && entry.file_name() != "node_modules" {
            check_links(&entry.path())?;
        }
    }
    Ok(())
}

// Windows MetadataExt::number_of_links is not available on stable Rust.
#[cfg(windows)]
fn hardlinked(path: &Path) -> io::Result<bool> {
    use std::os::windows::io::{AsRawHandle, RawHandle};

    #[repr(C)]
    #[derive(Default)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: RawHandle,
            class: i32,
            info: *mut FileStandardInfo,
            size: u32,
        ) -> i32;
    }

    let file = fs::File::open(path)?;
    let mut info = FileStandardInfo::default();
    let size = size_of::<FileStandardInfo>() as u32;
    // SAFETY: the file stays open, and class 1 requires a FILE_STANDARD_INFO buffer.
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), 1, &mut info, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.number_of_links > 1)
}

impl Package {
    fn run(&self, root: &Path) -> Result<()> {
        // Keep completion local to this installation: replacing the package also
        // removes the marker, even if the new package has the same version.
        let marker = self.dir.join(".tb-lifecycle");
        let mut hash = Sha512::new();
        let hooks = self
            .hooks
            .iter()
            .flat_map(|(event, body)| [*event, body.as_str()]);
        for value in [self.name.as_str(), &self.version].into_iter().chain(hooks) {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value);
        }
        let digest = hash.finalize();
        let previous = metadata(&marker)?;
        if let Some(meta) = &previous
            && meta.is_file()
            && meta.len() == digest.len() as u64
            && fs::read(&marker)? == digest[..]
        {
            return Ok(());
        }
        // An earlier hook may have replaced another package or one of its parents.
        let check_dir = || -> Result<()> {
            if real_dir(root, self.dir.strip_prefix(root)?)?.is_none() {
                return Err(fail(format!("package directory changed: {}", self.name)));
            }
            Ok(())
        };
        check_dir()?;
        check_links(&self.dir)?;
        if previous.is_some() {
            fs::remove_file(&marker)?;
        }
        // Never follow an existing marker link. An interrupted or failed run
        // leaves no valid digest, so the next install will retry the hooks.
        let mut completed = fs::File::create_new(&marker)?;
        let bins = self
            .dir
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .filter(|dir| !dir.ends_with("node_modules"))
            .map(|dir| dir.join("node_modules/.bin"));
        let inherited = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(bins.chain(env::split_paths(&inherited)))?;
        let manifest = self.dir.join("package.json");
        let cwd = env::current_dir()?;
        for (event, body) in &self.hooks {
            eprintln!("{}@{}: {event}", self.name, self.version);
            let status = scripts::shell(body, &[])?
                .current_dir(&self.dir)
                .env("PATH", &path)
                .env("INIT_CWD", &cwd)
                .env("npm_lifecycle_event", event)
                .env("npm_lifecycle_script", body)
                .env("npm_package_name", &self.name)
                .env("npm_package_version", &self.version)
                .env("npm_package_json", &manifest)
                .status()?;
            if !status.success() {
                return Err(fail(format!("{} {event} failed ({status})", self.name)));
            }
            check_dir()?;
        }
        completed.write_all(&digest)?;
        Ok(())
    }
}
