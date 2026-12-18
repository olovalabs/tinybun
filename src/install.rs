use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use node_semver::Range;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Result, fail,
    project::{Project, check_name, check_relative, dependencies, read_json, write_json},
    registry::{Package, Registry, satisfies},
};

const LOCK: &str = "tb.lock";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Backend {
    #[default]
    Copy,
    Hardlink,
    Linked,
}

impl Backend {
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value {
            Some("copy" | "copyfile") => Ok(Self::Copy),
            Some("hardlink") => Ok(Self::Hardlink),
            Some("linked") => Ok(Self::Linked),
            _ => Err(fail("--backend expects copyfile, hardlink or linked")),
        }
    }
}

#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
struct Lock {
    registry: String,
    packages: BTreeMap<String, Entry>,
    workspaces: BTreeMap<String, String>,
    #[serde(default)]
    bins: BTreeMap<String, String>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    spec: String,
    package: Package,
}

struct Plan<'a> {
    project: &'a Project,
    registry: &'a mut Registry,
    before: &'a Lock,
    after: Lock,
    frozen: bool,
    update: Option<Option<&'a str>>,
}

#[derive(Clone, Copy)]
pub enum Edit<'a> {
    Add(&'a str, bool),
    Remove(&'a str),
    Update(Option<&'a str>),
}

pub fn parse_spec(input: &str) -> Result<(&str, Option<&str>)> {
    let (name, spec) = match input.rfind('@') {
        Some(i) if i > 0 => (&input[..i], Some(&input[i + 1..])),
        _ => (input, None),
    };
    check_name(name)?;
    if spec == Some("") {
        return Err(fail("dependency specifier cannot be empty"));
    }
    Ok((name, spec))
}

pub fn apply(
    project: &mut Project,
    selected: Option<&str>,
    edits: &[Edit<'_>],
    frozen: bool,
    backend: Backend,
    offline: bool,
) -> Result<(usize, usize)> {
    let lock_path = project.root.join(LOCK);
    let previous: Option<Lock> = read_json(&lock_path)?;
    if frozen && previous.is_none() {
        return Err(fail("tb.lock is missing; run tb i first"));
    }
    let before = previous.unwrap_or_default();
    before.validate()?;
    let update = match edits {
        [Edit::Update(package)] => Some(*package),
        _ => None,
    };
    let mut registry = Registry::new(update.is_some())?;
    registry.set_offline(offline);
    if edits.len() > 1 {
        let current = direct(project.target(selected).0)?;
        let mut latest = Vec::new();
        for edit in edits {
            if let Edit::Add(input, _) = edit {
                let (name, version) = parse_spec(input)?;
                if version.is_none()
                    && !current.contains_key(name)
                    && !project.workspaces.contains_key(name)
                {
                    latest.push((name, "latest"));
                }
            }
        }
        registry.prime_latest(&latest)?;
    }
    let mut changed = false;
    for &edit in edits {
        changed |= change_manifest(project, selected, edit, &mut registry)?;
    }
    let after = Lock {
        registry: registry.origin.clone(),
        workspaces: project
            .workspaces
            .iter()
            .map(|(name, workspace)| (name.clone(), workspace.path.clone()))
            .collect(),
        ..Lock::default()
    };
    let mut plan = Plan {
        project,
        registry: &mut registry,
        before: &before,
        after,
        frozen,
        update,
    };
    plan.walk("", &[], direct(&project.manifest)?)?;
    for workspace in project.workspaces.values() {
        plan.walk(&workspace.path, &[""], direct(&workspace.manifest)?)?;
    }
    if let Some(Some(name)) = update
        && !plan
            .after
            .packages
            .keys()
            .any(|path| split_slot(path).is_some_and(|(_, installed)| installed == name))
    {
        return Err(fail(format!("{name} is not in the dependency graph")));
    }
    plan.dedupe();
    plan.check_peers()?;
    if frozen
        && (before.packages != plan.after.packages
            || before.workspaces != plan.after.workspaces
            || before.registry != plan.after.registry)
    {
        return Err(fail("tb.lock does not match package.json; run tb i"));
    }
    let (placed, reused) = plan.materialize(backend)?;
    if changed {
        let (manifest, dir) = project.target(selected);
        write_json(&dir.join("package.json"), manifest)?;
    }
    if !frozen && before != plan.after {
        write_json(&lock_path, &plan.after)?;
    }
    Ok((placed, reused))
}

pub fn list(project: &Project, selected: Option<&str>, all: bool) -> Result<()> {
    let lock: Lock =
        read_json(&project.root.join(LOCK))?.ok_or_else(|| fail("no tb.lock; run tb i first"))?;
    lock.validate()?;
    if all {
        for (path, entry) in &lock.packages {
            if entry.package.supports_platform() {
                println!("{path}@{}", entry.package.version);
            }
        }
        for (name, path) in &lock.workspaces {
            println!("{name} -> {path}");
        }
    } else {
        let owner = selected.map_or("", |name| &project.workspaces[name].path);
        for (name, (spec, _)) in direct(project.target(selected).0)? {
            let entry = lock
                .packages
                .get(&slot(owner, &name))
                .or_else(|| lock.packages.get(&slot("", &name)));
            if let Some(entry) = entry {
                if entry.package.supports_platform() {
                    println!("{name}@{}", entry.package.version);
                }
            } else if let Some(path) = lock.workspaces.get(&name) {
                println!("{name} -> {path}");
            } else {
                println!("{name}@{spec} (not locked)");
            }
        }
    }
    Ok(())
}

fn change_manifest(
    project: &mut Project,
    selected: Option<&str>,
    edit: Edit<'_>,
    registry: &mut Registry,
) -> Result<bool> {
    let manifest = project.target_mut(selected);
    const FIELDS: [&str; 3] = ["dependencies", "devDependencies", "optionalDependencies"];
    match edit {
        Edit::Add(input, dev) => {
            let (name, requested) = parse_spec(input)?;
            for field in FIELDS {
                dependencies(manifest, field)?;
            }
            let old_spec = FIELDS
                .iter()
                .find_map(|field| manifest.get(field)?.get(name)?.as_str());
            let field = if dev {
                "devDependencies"
            } else if manifest
                .get("devDependencies")
                .and_then(|v| v.get(name))
                .is_some()
                && requested.is_none()
            {
                "devDependencies"
            } else if manifest
                .get("optionalDependencies")
                .and_then(|v| v.get(name))
                .is_some()
                && requested.is_none()
            {
                "optionalDependencies"
            } else {
                "dependencies"
            };
            let spec = if let Some(requested) = requested {
                requested.to_owned()
            } else if let Some(spec) = old_spec {
                spec.to_owned()
            } else if let Some(workspace) = project.workspaces.get(name) {
                format!(
                    "^{}",
                    workspace
                        .manifest
                        .get("version")
                        .and_then(Value::as_str)
                        .ok_or_else(|| fail(format!("workspace {name} has no version")))?
                )
            } else {
                format!("^{}", registry.resolve(name, "latest")?.version)
            };
            let manifest = project.target_mut(selected);
            if manifest
                .get(field)
                .and_then(|v| v.get(name))
                .and_then(Value::as_str)
                == Some(&spec)
                && FIELDS
                    .iter()
                    .all(|f| *f == field || manifest.get(f).and_then(|v| v.get(name)).is_none())
            {
                return Ok(false);
            }
            for other in FIELDS {
                if other != field {
                    remove_from(manifest, other, name);
                }
            }
            manifest
                .as_object_mut()
                .unwrap()
                .entry(field)
                .or_insert_with(|| Value::Object(Default::default()))
                .as_object_mut()
                .unwrap()
                .insert(name.to_owned(), Value::String(spec));
            Ok(true)
        }
        Edit::Remove(name) => {
            check_name(name)?;
            let mut removed = false;
            for field in FIELDS {
                removed |= remove_from(manifest, field, name);
            }
            if !removed {
                return Err(fail(format!("{name} is not a direct dependency")));
            }
            Ok(true)
        }
        Edit::Update(_) => Ok(false),
    }
}

fn remove_from(manifest: &mut Value, field: &str, name: &str) -> bool {
    manifest
        .get_mut(field)
        .and_then(Value::as_object_mut)
        .and_then(|map| map.remove(name))
        .is_some()
}

type Requests = BTreeMap<String, (String, bool)>;
pub(crate) fn direct(manifest: &Value) -> Result<Requests> {
    let mut out = Requests::new();
    for (name, range) in dependencies(manifest, "peerDependencies")? {
        if manifest["peerDependenciesMeta"][&name]["optional"] != true {
            out.insert(name, (range, false));
        }
    }
    for field in ["devDependencies", "dependencies", "optionalDependencies"] {
        out.extend(
            dependencies(manifest, field)?
                .into_iter()
                .map(|(name, spec)| (name, (spec, field == "optionalDependencies"))),
        );
    }
    Ok(out)
}

fn package_requests(package: &Package) -> Requests {
    package
        .dependencies
        .iter()
        .map(|(name, spec)| (name.clone(), (spec.clone(), false)))
        .chain(
            package
                .optional
                .iter()
                .map(|(name, spec)| (name.clone(), (spec.clone(), true))),
        )
        .collect()
}

pub(crate) fn slot(owner: &str, name: &str) -> String {
    if owner.is_empty() {
        format!("node_modules/{name}")
    } else {
        format!("{owner}/node_modules/{name}")
    }
}

fn version_matches(version: &str, spec: &str) -> bool {
    spec.parse::<Range>()
        .is_ok_and(|range| satisfies(version, &range))
}

impl Plan<'_> {
    fn walk(&mut self, owner: &str, ancestors: &[&str], requests: Requests) -> Result<()> {
        if ancestors.len() > 128 {
            return Err(fail("dependency nesting exceeds 128 levels"));
        }
        let mut placed = Vec::new();
        let mut pending = requests;
        while !pending.is_empty() {
            let mut batch = Vec::new();
            for (name, (mut spec, optional)) in std::mem::take(&mut pending) {
                check_name(&name)?;
                if !owner.is_empty() {
                    let manifest = &self.project.manifest;
                    if let Some(replacement) = manifest["overrides"][&name]
                        .as_str()
                        .or_else(|| manifest["resolutions"][&name].as_str())
                        .or_else(|| manifest["resolutions"][format!("**/{name}")].as_str())
                    {
                        spec = replacement.to_owned();
                    }
                }
                let location = slot(owner, &name);
                let inherited = ancestors
                    .iter()
                    .find_map(|scope| self.after.packages.get(&slot(scope, &name)));
                if inherited.is_some_and(|entry| {
                    entry.package.supports_platform()
                        && (version_matches(&entry.package.version, &spec) || entry.spec == spec)
                }) {
                    continue;
                }
                if let Some(workspace) = self.project.workspaces.get(&name) {
                    let version = workspace
                        .manifest
                        .get("version")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let workspace_range = spec.strip_prefix("workspace:");
                    if inherited.is_none()
                        && (version_matches(version, workspace_range.unwrap_or(&spec))
                            || matches!(workspace_range, Some("*" | "^" | "~")))
                    {
                        continue;
                    }
                    if owner.is_empty() || workspace_range.is_some() {
                        return Err(fail(format!(
                            "workspace {name}@{version} does not satisfy {spec}"
                        )));
                    }
                } else if spec.starts_with("workspace:") {
                    return Err(fail(format!("missing workspace: {name}")));
                }
                let refreshing = self
                    .update
                    .is_some_and(|package| package.is_none_or(|p| p == name));
                let locked = self
                    .before
                    .packages
                    .get(&location)
                    .filter(|entry| entry.spec == spec)
                    .or_else(|| {
                        // A previous pass may have hoisted a shared dependency.
                        if owner.is_empty() || self.before.packages.contains_key(&location) {
                            return None;
                        }
                        // If an entire subtree moved, its descendants moved with it.
                        let mut parent = owner;
                        while let Some((outer, dep)) = split_slot(parent) {
                            if let Some(entry) = self
                                .before
                                .packages
                                .get(&format!("{}{}", slot("", dep), &location[parent.len()..]))
                                .filter(|entry| entry.spec == spec)
                            {
                                return Some(entry);
                            }
                            parent = outer;
                        }
                        self.before.packages.get(&slot("", &name)).filter(|entry| {
                            version_matches(&entry.package.version, &spec) || entry.spec == spec
                        })
                    })
                    .filter(|_| !refreshing && self.before.registry == self.registry.origin);
                if locked.is_none() && self.frozen {
                    return Err(fail(format!("tb.lock has no match for {name}@{spec}")));
                }
                batch.push((name, spec, optional, location, locked));
            }
            let unresolved: Vec<_> = batch
                .iter()
                .filter(|entry| entry.4.is_none())
                .map(|(name, spec, ..)| (name.as_str(), spec.as_str()))
                .collect();
            let mut resolved = self.registry.resolve_many(&unresolved)?.into_iter();
            let start = placed.len();
            for (name, spec, optional, location, locked) in batch {
                let package = match locked {
                    Some(entry) => entry.package.clone(),
                    None => resolved.next().unwrap(),
                };
                if !package.supports_platform() {
                    if optional {
                        self.after
                            .packages
                            .insert(location, Entry { spec, package });
                        continue;
                    }
                    return Err(fail(format!(
                        "{name}@{} does not support this platform",
                        package.version
                    )));
                }
                placed.push((location.clone(), package_requests(&package)));
                self.after
                    .packages
                    .insert(location, Entry { spec, package });
            }
            for (location, _) in &placed[start..] {
                let package = &self.after.packages[location].package;
                for (peer, range) in &package.peers {
                    check_name(peer)?;
                    if package.peer_meta.get(peer).is_some_and(|m| m.optional)
                        || self.after.packages.contains_key(&slot(owner, peer))
                        || self.project.workspaces.contains_key(peer)
                        || ancestors
                            .iter()
                            .any(|parent| self.after.packages.contains_key(&slot(parent, peer)))
                    {
                        continue;
                    }
                    let (wanted, _) = pending
                        .entry(peer.clone())
                        .or_insert_with(|| (range.clone(), false));
                    if wanted != range {
                        if wanted
                            .split("||")
                            .count()
                            .saturating_mul(range.split("||").count())
                            > 128
                        {
                            return Err(fail(format!(
                                "specify {peer} directly to disambiguate its peer ranges"
                            )));
                        }
                        *wanted = wanted
                            .split("||")
                            .flat_map(|a| range.split("||").map(move |b| format!("{a} {b}")))
                            .collect::<Vec<_>>()
                            .join(" || ");
                    }
                }
            }
        }
        if !placed.is_empty() {
            let scopes: Vec<_> = std::iter::once(owner)
                .chain(ancestors.iter().copied())
                .collect();
            for (location, requests) in placed {
                self.walk(&location, &scopes, requests)?;
            }
        }
        Ok(())
    }

    fn dedupe(&mut self) {
        // Hoist only identical trees. A peer-dependent subtree must keep its
        // original resolution context. Never displace a root or workspace.
        let mut groups = BTreeMap::<(&str, &str), Vec<&str>>::new();
        for (path, entry) in &self.after.packages {
            let (owner, name) = split_slot(path).unwrap();
            if !owner.is_empty()
                && entry.package.supports_platform()
                && !self.after.packages.contains_key(&slot("", name))
                && !self.project.workspaces.contains_key(name)
            {
                groups
                    .entry((name, &entry.package.version))
                    .or_default()
                    .push(path);
            }
        }
        let mut promotions = Vec::new();
        for ((name, _), paths) in groups {
            if paths.len() < 2 {
                continue;
            }
            let tree = |path: &str| {
                let prefix = format!("{path}/node_modules/");
                let mut entries = vec![("", &self.after.packages[path])];
                entries.extend(
                    self.after
                        .packages
                        .range(prefix.clone()..)
                        .take_while(|(p, _)| p.starts_with(&prefix))
                        .map(|(p, e)| (&p[path.len()..], e)),
                );
                entries
            };
            let first = tree(paths[0]);
            if first.iter().any(|(suffix, e)| {
                let child = format!("{}{}", paths[0], suffix);
                !e.package.peers.is_empty()
                    || e.package
                        .dependencies
                        .keys()
                        .chain(e.package.optional.keys())
                        .any(|dep| !self.after.packages.contains_key(&slot(&child, dep)))
            }) {
                continue;
            }
            if paths[1..].iter().all(|p| {
                let other = tree(p);
                other.len() == first.len()
                    && other
                        .iter()
                        .zip(&first)
                        .all(|((a, x), (b, y))| a == b && x.package == y.package)
            }) {
                promotions.push((
                    slot("", name),
                    paths.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                    first
                        .into_iter()
                        .map(|(s, _)| s.to_owned())
                        .collect::<Vec<_>>(),
                ));
            }
        }
        promotions.sort_by_key(|(_, paths, _)| paths[0].len());
        for (root, paths, suffixes) in promotions {
            if self.after.packages.contains_key(&root)
                || paths.iter().any(|p| !self.after.packages.contains_key(p))
            {
                continue;
            }
            for path in paths {
                for suffix in &suffixes {
                    if let Some(entry) = self.after.packages.remove(&format!("{path}{suffix}")) {
                        self.after
                            .packages
                            .entry(format!("{root}{suffix}"))
                            .or_insert(entry);
                    }
                }
            }
        }
    }

    fn check_peers(&self) -> Result<()> {
        for (path, entry) in &self.after.packages {
            if !entry.package.supports_platform() {
                continue;
            }
            for (name, range) in &entry.package.peers {
                check_name(name)?;
                let mut owner = path.as_str();
                let actual = loop {
                    let parent = split_slot(owner).map_or("", |(parent, _)| parent);
                    if let Some(peer) = self
                        .after
                        .packages
                        .get(&slot(parent, name))
                        .filter(|peer| peer.package.supports_platform())
                    {
                        break Some(peer.package.version.as_str());
                    }
                    if parent.is_empty() {
                        break self
                            .project
                            .workspaces
                            .get(name)
                            .and_then(|w| w.manifest.get("version"))
                            .and_then(Value::as_str);
                    }
                    owner = parent;
                };
                if actual.is_some_and(|v| version_matches(v, range))
                    || actual.is_none()
                        && entry
                            .package
                            .peer_meta
                            .get(name)
                            .is_some_and(|meta| meta.optional)
                {
                    continue;
                }
                return Err(fail(format!(
                    "{path} requires peer {name}@{range}; declare a compatible version in the project"
                )));
            }
        }
        Ok(())
    }

    fn materialize(&mut self, backend: Backend) -> Result<(usize, usize)> {
        let root = &self.project.root;
        let marker = root.join("node_modules/.tb-hardlink");
        let shared = backend != Backend::Copy;
        let was_shared = marker.try_exists()?;
        if shared && !was_shared {
            // Record sharing before publishing any links, including partial installs.
            fs::create_dir_all(marker.parent().unwrap())?;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)?;
        }
        let mut downloads = Vec::new();
        let mut needed = Vec::new();
        for (path, entry) in &self.after.packages {
            if entry.package.supports_platform()
                && (shared != was_shared
                    || self
                        .before
                        .packages
                        .get(path)
                        .is_none_or(|old| old.package.dist != entry.package.dist)
                    || !root.join(path).join("package.json").is_file())
            {
                downloads.push(&entry.package);
                needed.push(path);
            }
        }
        let mut ready = needed
            .into_iter()
            .zip(self.registry.download_many(&downloads, shared)?)
            .peekable();
        let mut stale: Vec<_> = self
            .before
            .packages
            .keys()
            .filter(|p| {
                self.after
                    .packages
                    .get(*p)
                    .is_none_or(|entry| !entry.package.supports_platform())
            })
            .collect();
        stale.sort_unstable_by_key(|p| std::cmp::Reverse(p.len()));
        for path in stale {
            remove_entry(&root.join(path))?;
        }
        for (name, old) in &self.before.workspaces {
            if self.after.workspaces.get(name) != Some(old) {
                remove_matching_link(&root.join(slot("", name)), &root.join(old))?;
            }
        }
        for (name, path) in &self.after.workspaces {
            let link = root.join(slot("", name));
            let target = root.join(path);
            if is_link_to(&link, &target) {
                continue;
            }
            if link.symlink_metadata().is_ok() {
                return Err(fail(format!(
                    "workspace link conflicts with {}",
                    link.display()
                )));
            }
            fs::create_dir_all(link.parent().unwrap())?;
            link_dir(&target, &link)?;
        }
        let mut installed = 0;
        let mut reused = 0;
        let mut bins = BTreeMap::new();
        for (path, entry) in &self.after.packages {
            if !entry.package.supports_platform() {
                continue;
            }
            let (owner, name) = split_slot(path).unwrap();
            let dest = root.join(path);
            let package = &entry.package;
            // Node resolves imports relative to a link's real path. A package with
            // dependencies must stay in the project's own node_modules tree.
            let leaf = backend == Backend::Linked
                && package.dependencies.is_empty()
                && package.optional.is_empty()
                && package.peers.is_empty();
            let manifest_path = dest.join("package.json");
            let manifest = if shared == was_shared
                && self
                    .before
                    .packages
                    .get(path)
                    .is_some_and(|old| old.package.dist == package.dist)
            {
                read_json::<Value>(&manifest_path)
                    .ok()
                    .flatten()
                    .filter(|manifest| {
                        manifest.get("name").and_then(Value::as_str) == Some(name)
                            && manifest.get("version").and_then(Value::as_str)
                                == Some(&package.version)
                            && dest.is_symlink() == (leaf && manifest.get("bin").is_none())
                    })
            } else {
                None
            };
            let manifest = if let Some(manifest) = manifest {
                reused += 1;
                manifest
            } else {
                let cached = match ready.next_if(|(key, _)| *key == path) {
                    Some((_, dir)) => dir,
                    None => self.registry.files(package, shared)?,
                };
                let manifest: Value =
                    read_json(&cached.join("package.json"))?.ok_or_else(|| {
                        fail(format!(
                            "missing manifest for {name}@{}",
                            entry.package.version
                        ))
                    })?;
                if manifest.get("name").and_then(Value::as_str) != Some(name)
                    || manifest.get("version").and_then(Value::as_str)
                        != Some(&entry.package.version)
                {
                    return Err(fail(format!(
                        "cached manifest does not match {name}@{}",
                        entry.package.version
                    )));
                }
                let placement = if leaf && manifest.get("bin").is_none() {
                    Backend::Linked
                } else if shared {
                    Backend::Hardlink
                } else {
                    Backend::Copy
                };
                place_package(&cached, &dest, placement)?;
                installed += 1;
                manifest
            };
            collect_bins(&mut bins, &manifest, owner, name, path)?;
        }
        for (name, w) in &self.project.workspaces {
            collect_bins(&mut bins, &w.manifest, "", name, &w.path)?;
        }
        for (path, target) in &self.before.bins {
            if bins.get(path) != Some(target) {
                remove_bin(&root.join(path), &root.join(target))?;
            }
        }
        for (path, target) in &bins {
            let bin = root.join(path);
            let target = root.join(target);
            if !target.is_file() {
                return Err(fail(format!(
                    "package bin does not exist: {}",
                    target.display()
                )));
            }
            install_bin(&bin, &target)?;
        }
        if !shared && was_shared {
            fs::remove_file(marker)?;
        }
        self.after.bins = bins;
        Ok((installed, reused))
    }
}

pub(crate) fn split_slot(path: &str) -> Option<(&str, &str)> {
    path.rsplit_once("/node_modules/")
        .or_else(|| path.strip_prefix("node_modules/").map(|name| ("", name)))
}

impl Lock {
    fn validate(&self) -> Result<()> {
        for (name, path) in &self.workspaces {
            check_name(name)?;
            check_relative(Path::new(path))?;
        }
        for path in self.packages.keys() {
            check_relative(Path::new(path))?;
            let (owner, name) =
                split_slot(path).ok_or_else(|| fail("invalid package path in tb.lock"))?;
            check_name(name)?;
            if !owner.is_empty()
                && !self.packages.contains_key(owner)
                && !self.workspaces.values().any(|path| path == owner)
            {
                return Err(fail("invalid package owner in tb.lock"));
            }
        }
        for (path, target) in &self.bins {
            check_relative(Path::new(path))?;
            check_relative(Path::new(target))?;
            let (owner, name) =
                split_slot(path).ok_or_else(|| fail("invalid bin path in tb.lock"))?;
            check_name(
                name.strip_prefix(".bin/")
                    .ok_or_else(|| fail("invalid bin path in tb.lock"))?,
            )?;
            if !owner.is_empty()
                && !self.packages.contains_key(owner)
                && !self.workspaces.values().any(|path| path == owner)
            {
                return Err(fail("invalid bin owner in tb.lock"));
            }
        }
        Ok(())
    }
}

fn place_package(src: &Path, dest: &Path, backend: Backend) -> io::Result<()> {
    let parent = dest.parent().unwrap();
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    if backend == Backend::Linked {
        let link = staging.path().join("package");
        match link_dir(&std::path::absolute(src)?, &link) {
            Ok(()) => {
                remove_entry(dest)?;
                return fs::rename(link, dest);
            }
            // NTFS can leave an empty directory behind if setting the reparse point failed.
            Err(e) if link_unavailable(&e) => remove_entry(&link)?,
            Err(e) => return Err(e),
        }
    }

    let hardlink = backend != Backend::Copy;
    #[cfg(unix)]
    let hardlink = hardlink && {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(src)?.dev() == fs::metadata(parent)?.dev()
    };
    placement::install(src, staging.path(), hardlink)?;
    remove_entry(dest)?;
    fs::rename(staging.path(), dest)
}

fn link_unavailable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::CrossesDevices
            | io::ErrorKind::Unsupported
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::TooManyLinks
    ) || cfg!(windows) && matches!(error.raw_os_error(), Some(1 | 50 | 1314))
}

mod placement {
    use super::*;
    #[cfg(unix)]
    use rustix::fs::{AtFlags, linkat};
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Directory {
        src: PathBuf,
        dest: PathBuf,
        files: Vec<OsString>,
    }

    fn scan(src: &Path, dest: &Path, dirs: &mut Vec<Directory>) -> io::Result<()> {
        let mut files = Vec::new();
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_file() {
                files.push(entry.file_name());
            } else if ty.is_dir() {
                let out = dest.join(entry.file_name());
                fs::create_dir(&out)?;
                scan(&entry.path(), &out, dirs)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected entry in package cache",
                ));
            }
        }
        if !files.is_empty() {
            dirs.push(Directory {
                src: src.into(),
                dest: dest.into(),
                files,
            });
        }
        Ok(())
    }

    impl Directory {
        fn place(&self, hardlink: bool) -> io::Result<()> {
            #[cfg(unix)]
            if hardlink {
                let src = fs::File::open(&self.src)?;
                let dest = fs::File::open(&self.dest)?;
                for name in &self.files {
                    if let Err(errno) = linkat(&src, name, &dest, name, AtFlags::empty()) {
                        let error = io::Error::from(errno);
                        if !link_unavailable(&error) {
                            return Err(error);
                        }
                        fs::copy(self.src.join(name), self.dest.join(name))?;
                    }
                }
                return Ok(());
            }
            let mut src = self.src.clone();
            let mut dest = self.dest.clone();
            for name in &self.files {
                src.push(name);
                dest.push(name);
                #[cfg(not(unix))]
                let linked = hardlink
                    && match fs::hard_link(&src, &dest) {
                        Ok(()) => true,
                        Err(error) if link_unavailable(&error) => false,
                        Err(error) => return Err(error),
                    };
                #[cfg(unix)]
                let linked = false;
                if !linked {
                    fs::copy(&src, &dest)?;
                }
                src.pop();
                dest.pop();
            }
            Ok(())
        }
    }

    pub(super) fn install(src: &Path, dest: &Path, hardlink: bool) -> io::Result<()> {
        let mut dirs = Vec::new();
        scan(src, dest, &mut dirs)?;
        let count = dirs.iter().map(|dir| dir.files.len()).sum::<usize>();
        let workers = (count / 128).clamp(1, 4).min(dirs.len());
        if workers <= 1 {
            return dirs.iter().try_for_each(|dir| dir.place(hardlink));
        }
        // Assign each destination directory to one worker to avoid inode lock contention.
        dirs.sort_unstable_by_key(|dir| std::cmp::Reverse(dir.files.len()));
        let next = AtomicUsize::new(0);
        let run = || -> io::Result<()> {
            while let Some(dir) = dirs.get(next.fetch_add(1, Ordering::Relaxed)) {
                dir.place(hardlink)?;
            }
            Ok(())
        };
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers - 1);
            for _ in 1..workers {
                // If thread creation is restricted, the calling thread drains the queue.
                if let Ok(handle) = std::thread::Builder::new().spawn_scoped(scope, run) {
                    handles.push(handle);
                }
            }
            run()?;
            for handle in handles {
                handle.join().unwrap()?;
            }
            Ok(())
        })
    }
}

fn remove_entry(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        #[cfg(windows)]
        Ok(meta) if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x410 == 0x410 => {
            // Directory reparse point (junction or symlink): never traverse its target.
            fs::remove_dir(path)
        }
        Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn is_link_to(link: &Path, target: &Path) -> bool {
    fs::read_link(link).is_ok_and(|value| {
        value == target
            || cfg!(windows)
                && value
                    .canonicalize()
                    .is_ok_and(|resolved| resolved == target)
    })
}
fn remove_matching_link(link: &Path, target: &Path) -> io::Result<()> {
    if is_link_to(link, target) {
        remove_entry(link)?;
    }
    Ok(())
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    junction::create(target, link)
}

fn collect_bins(
    bins: &mut BTreeMap<String, String>,
    manifest: &Value,
    owner: &str,
    name: &str,
    path: &str,
) -> Result<()> {
    let mut collect = |bin: &str, file: &str| -> Result<()> {
        check_name(bin)?;
        if bin.contains('/') {
            return Err(fail(format!("invalid executable name: {bin}")));
        }
        let file = file.strip_prefix("./").unwrap_or(file);
        check_relative(Path::new(file))?;
        let key = slot(owner, &format!(".bin/{bin}"));
        bins.entry(key).or_insert_with(|| format!("{path}/{file}"));
        Ok(())
    };
    if let Some(bin) = manifest.get("bin") {
        if let Some(file) = bin.as_str() {
            collect(name.rsplit('/').next().unwrap(), file)?;
        } else if let Some(map) = bin.as_object() {
            for (name, file) in map {
                collect(name, file.as_str().ok_or_else(|| fail("invalid bin path"))?)?;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn install_bin(bin: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = fs::metadata(target)?;
    let mode = metadata.permissions().mode();
    if mode & 0o111 == 0 {
        let permissions = fs::Permissions::from_mode(mode | 0o111);
        if metadata.nlink() > 1 {
            let mut private = tempfile::NamedTempFile::new_in(target.parent().unwrap())?;
            io::copy(&mut fs::File::open(target)?, private.as_file_mut())?;
            private.as_file().set_permissions(permissions)?;
            private.persist(target)?;
        } else {
            fs::set_permissions(target, permissions)?;
        }
    }
    if is_link_to(bin, target) {
        return Ok(());
    }
    fs::create_dir_all(bin.parent().unwrap())?;
    std::os::unix::fs::symlink(target, bin)?;
    Ok(())
}
#[cfg(unix)]
fn remove_bin(bin: &Path, target: &Path) -> Result<()> {
    Ok(remove_matching_link(bin, target)?)
}

#[cfg(windows)]
fn shim(bin: &Path, target: &Path) -> Result<(std::path::PathBuf, String)> {
    use std::io::Read;
    let target_path = target
        .to_str()
        .filter(|s| !s.contains(['"', '%', '\r', '\n']))
        .ok_or_else(|| fail("cannot represent bin path in a Windows command shim"))?;
    let mut prefix = [0; 64];
    let n = fs::File::open(target)?.read(&mut prefix)?;
    let shebang = prefix[..n]
        .split(|b| *b == b'\n')
        .next()
        .unwrap_or_default();
    let node = shebang.starts_with(b"#!") && shebang.windows(4).any(|part| part == b"node");
    let mut filename = bin.as_os_str().to_owned();
    filename.push(".cmd");
    Ok((
        filename.into(),
        format!(
            "@echo off\r\n{}\"{target_path}\" %*\r\n",
            if node { "node " } else { "" }
        ),
    ))
}
#[cfg(windows)]
fn install_bin(bin: &Path, target: &Path) -> Result<()> {
    let (path, contents) = shim(bin, target)?;
    if fs::read_to_string(&path).is_ok_and(|s| s == contents) {
        return Ok(());
    }
    if path.try_exists()? {
        return Err(fail(format!("bin conflicts with {}", path.display())));
    }
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, contents)?;
    Ok(())
}
#[cfg(windows)]
fn remove_bin(bin: &Path, _target: &Path) -> Result<()> {
    let mut filename = bin.as_os_str().to_owned();
    filename.push(".cmd");
    remove_entry(Path::new(&filename))?;
    Ok(())
}
