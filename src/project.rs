use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::{Result, fail};

pub type Dependencies = BTreeMap<String, String>;

pub struct Project {
    pub root: PathBuf,
    pub manifest: Value,
    pub workspaces: BTreeMap<String, Workspace>,
    current: Option<String>,
}

pub struct Workspace {
    pub path: String,
    pub manifest: Value,
}

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).map_err(|e| fail(format!("{}: {e}", path.display())))?,
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    use io::Write;
    let mut tmp = NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| fail("missing output directory"))?,
    )?;
    {
        let mut output = io::BufWriter::new(tmp.as_file_mut());
        serde_json::to_writer_pretty(&mut output, value)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    if let Ok(metadata) = path.metadata() {
        tmp.as_file().set_permissions(metadata.permissions())?;
    }
    tmp.persist(path)?;
    Ok(())
}

pub fn check_name(name: &str) -> Result<()> {
    fn part(s: &str) -> bool {
        !s.is_empty()
            && !s.starts_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'~'))
    }
    let valid = if let Some(s) = name.strip_prefix('@') {
        s.split_once('/')
            .is_some_and(|(scope, name)| part(scope) && part(name))
    } else {
        part(name)
    };
    if !valid {
        return Err(fail(format!("invalid npm package name: {name}")));
    }
    Ok(())
}

pub fn check_relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() || !path.components().all(|p| matches!(p, Component::Normal(s) if s.to_str().is_some_and(|s| !s.contains(['\\', ':', '\0'])))) {
        return Err(fail(format!("unsafe relative path: {}", path.display())));
    }
    Ok(())
}

pub fn init(dir: &Path, name: Option<&str>) -> Result<()> {
    let path = dir.join("package.json");
    if path.try_exists()? {
        return Err(fail("package.json already exists"));
    }
    let default = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_ascii_lowercase();
    let name = name.unwrap_or(&default);
    check_name(name)?;
    write_json(
        &path,
        &json!({"name": name, "version": "0.1.0", "private": true, "type": "module"}),
    )?;
    println!("Initialized {name}");
    Ok(())
}

impl Project {
    pub fn tool(root: &Path, name: &str, spec: &str) -> Self {
        Self {
            root: root.into(),
            manifest: json!({"private": true, "dependencies": {(name): spec}}),
            workspaces: BTreeMap::new(),
            current: None,
        }
    }

    pub fn open(cwd: &Path) -> Result<Self> {
        let mut nearest = None;
        for dir in cwd.ancestors() {
            let Some(manifest) = read_json::<Value>(&dir.join("package.json"))? else {
                continue;
            };
            if !manifest.is_object() {
                return Err(fail("package.json must contain an object"));
            }
            let workspaces = discover(dir, &manifest)?;
            let current = workspaces
                .iter()
                .find(|(_, w)| cwd.starts_with(dir.join(&w.path)))
                .map(|(name, _)| name.clone());
            let project = Self {
                root: dir.into(),
                manifest,
                workspaces,
                current,
            };
            if dir == cwd && !project.workspaces.is_empty() || project.current.is_some() {
                return Ok(project);
            }
            nearest.get_or_insert(project);
        }
        nearest.ok_or_else(|| fail("no package.json found; run tb init first"))
    }

    pub fn selection(&self, name: Option<&str>) -> Result<Option<String>> {
        let Some(name) = name.or(self.current.as_deref()) else {
            return Ok(None);
        };
        if self.workspaces.contains_key(name) {
            return Ok(Some(name.to_owned()));
        }
        let path = name.trim_start_matches("./").trim_end_matches('/');
        self.workspaces
            .iter()
            .find(|(_, w)| w.path == path)
            .map(|(key, _)| Some(key.clone()))
            .ok_or_else(|| fail(format!("unknown workspace: {name}")))
    }

    pub fn target(&self, selected: Option<&str>) -> (&Value, PathBuf) {
        if let Some(name) = selected {
            let w = &self.workspaces[name];
            (&w.manifest, self.root.join(&w.path))
        } else {
            (&self.manifest, self.root.clone())
        }
    }

    pub fn target_mut(&mut self, selected: Option<&str>) -> &mut Value {
        if let Some(name) = selected {
            &mut self.workspaces.get_mut(name).unwrap().manifest
        } else {
            &mut self.manifest
        }
    }
}

pub fn dependencies(value: &Value, field: &str) -> Result<Dependencies> {
    let Some(value) = value.get(field) else {
        return Ok(BTreeMap::new());
    };
    value
        .as_object()
        .ok_or_else(|| fail(format!("{field} must be an object")))?
        .iter()
        .map(|(name, value)| {
            check_name(name)?;
            let spec = value
                .as_str()
                .ok_or_else(|| fail(format!("{field}.{name} must be a string")))?;
            Ok((name.clone(), spec.to_owned()))
        })
        .collect()
}

fn discover(root: &Path, manifest: &Value) -> Result<BTreeMap<String, Workspace>> {
    let Some(workspaces) = manifest.get("workspaces") else {
        return Ok(BTreeMap::new());
    };
    let patterns = workspaces
        .as_array()
        .ok_or_else(|| fail("workspaces must be an array of paths or globs"))?;
    let mut found: BTreeMap<String, Workspace> = BTreeMap::new();
    for value in patterns {
        let pattern = value
            .as_str()
            .ok_or_else(|| fail("workspace pattern must be a string"))?;
        let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
        let pattern = Path::new(pattern);
        check_relative(pattern)?;
        let full = format!(
            "{}/{}",
            glob::Pattern::escape(
                root.to_str()
                    .ok_or_else(|| fail("workspace root is not UTF-8"))?
            ),
            pattern.display()
        );
        for entry in glob::glob(&full)? {
            let dir = entry?;
            let Some(manifest) = read_json::<Value>(&dir.join("package.json"))? else {
                continue;
            };
            let path = dir
                .strip_prefix(root)?
                .to_str()
                .ok_or_else(|| fail("workspace path is not UTF-8"))?
                .replace('\\', "/");
            let canonical = dir.canonicalize()?;
            #[cfg(windows)]
            let canonical = dunce::simplified(&canonical);
            if !canonical.starts_with(root)
                || Path::new(&path)
                    .components()
                    .any(|p| p.as_os_str() == "node_modules")
            {
                return Err(fail(format!(
                    "workspace path must be inside the project and outside node_modules: {path}"
                )));
            }
            let name = manifest
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| fail(format!("workspace {path} has no package name")))?;
            check_name(name)?;
            if let Some(prior) = found.get(name) {
                if prior.path != path {
                    return Err(fail(format!("duplicate workspace name: {name}")));
                }
            } else {
                found.insert(name.to_owned(), Workspace { path, manifest });
            }
        }
    }
    Ok(found)
}
