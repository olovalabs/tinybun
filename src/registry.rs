use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
use ureq::Agent as Client;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod http;
use flate2::read::GzDecoder;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
use http::Client;
use node_semver::{Range, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use crate::{
    Result, fail,
    project::{Dependencies, check_name, check_relative, read_json, write_json},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub version: String,
    pub dist: Dist,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: Dependencies,
    #[serde(
        default,
        rename = "optionalDependencies",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub optional: Dependencies,
    #[serde(
        default,
        rename = "peerDependencies",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub peers: Dependencies,
    #[serde(
        default,
        rename = "peerDependenciesMeta",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub peer_meta: BTreeMap<String, PeerMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpu: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub libc: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMeta {
    #[serde(default)]
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dist {
    pub tarball: String,
    pub integrity: String,
}

#[derive(Deserialize)]
struct Packument {
    #[serde(rename = "dist-tags")]
    tags: BTreeMap<String, String>,
    versions: BTreeMap<String, Box<serde_json::value::RawValue>>,
}

pub struct Registry {
    pub origin: String,
    cache: PathBuf,
    client: Option<Client>,
    metadata: HashMap<String, Packument>,
    latest: HashMap<String, Package>,
    refresh: bool,
    offline: bool,
}

impl Registry {
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    pub fn new(refresh: bool) -> Result<Self> {
        let origin = std::env::var("TB_REGISTRY")
            .or_else(|_| std::env::var("npm_config_registry"))
            .unwrap_or_else(|_| "https://registry.npmjs.org".into());
        check_url(&origin)?;
        let cache = std::env::var_os("TB_CACHE_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                if cfg!(windows) {
                    std::env::var_os("LOCALAPPDATA")
                        .map(PathBuf::from)
                        .map(|p| p.join("tb").join("Cache"))
                } else {
                    std::env::var_os("XDG_CACHE_HOME")
                        .map(PathBuf::from)
                        .or_else(|| {
                            std::env::var_os("HOME")
                                .map(PathBuf::from)
                                .map(|p| p.join(".cache"))
                        })
                        .map(|p| p.join("tb"))
                }
            })
            .ok_or_else(|| fail("set TB_CACHE_DIR to a writable cache directory"))?;
        Ok(Self {
            origin: origin.trim_end_matches('/').into(),
            cache,
            client: None,
            metadata: HashMap::new(),
            latest: HashMap::new(),
            refresh,
            offline: false,
        })
    }

    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    // Each worker owns its connection and parser state. Join in request order so
    // network scheduling cannot affect dependency selection or the lockfile.
    fn batch<T: Sync, R: Send>(
        &mut self,
        tasks: &[T],
        work: impl Fn(&mut Self, &T) -> Result<R> + Sync,
    ) -> Result<Vec<R>> {
        if tasks.len() <= 1 || self.offline {
            return tasks.iter().map(|task| work(self, task)).collect();
        }
        let refresh = self.refresh;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            let work = &work;
            let mut chunks = tasks.chunks(tasks.len().div_ceil(6));
            let first = chunks.next().unwrap();
            for chunk in chunks {
                handles.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    let mut worker = Self::new(refresh).map_err(|e| e.to_string())?;
                    chunk
                        .iter()
                        .map(|task| work(&mut worker, task).map_err(|e| e.to_string()))
                        .collect::<Result<Vec<R>, String>>()
                })?);
            }
            let mut results = Vec::with_capacity(tasks.len());
            for task in first {
                results.push(work(self, task)?);
            }
            for handle in handles {
                results.extend(
                    handle
                        .join()
                        .map_err(|_| fail("registry worker panicked"))?
                        .map_err(fail)?,
                );
            }
            Ok(results)
        })
    }

    pub fn resolve_many(&mut self, requests: &[(&str, &str)]) -> Result<Vec<Package>> {
        if requests
            .iter()
            .all(|(name, _)| self.latest.contains_key(*name))
        {
            return requests
                .iter()
                .map(|(name, spec)| self.resolve(name, spec))
                .collect();
        }
        self.batch(requests, |worker, &(name, spec)| worker.resolve(name, spec))
    }

    pub fn prime_latest(&mut self, names: &[(&str, &str)]) -> Result<()> {
        if names.len() > 1 {
            for ((name, _), package) in names.iter().zip(self.resolve_many(names)?) {
                self.latest.insert((*name).into(), package);
            }
        }
        Ok(())
    }

    pub fn download_many(&mut self, packages: &[&Package], shared: bool) -> Result<Vec<PathBuf>> {
        self.batch(packages, |worker, package| worker.files(package, shared))
    }

    pub fn resolve(&mut self, name: &str, spec: &str) -> Result<Package> {
        check_name(name)?;
        let range = spec.parse::<Range>().ok();
        if range.is_none()
            && (spec.is_empty()
                || !spec
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
        {
            return Err(fail(format!(
                "{name}: unsupported dependency specifier {spec}"
            )));
        }
        let eligible = |package: &Package| {
            spec == "latest"
                || range
                    .as_ref()
                    .is_some_and(|range| satisfies(&package.version, range))
        };
        if let Some(package) = self.latest.get(name).filter(|package| eligible(package)) {
            return Ok(package.clone());
        }
        if !self.metadata.contains_key(name) {
            let escaped = name.replace('/', "%2f");
            let folder = self
                .cache
                .join("metadata")
                .join(format!("{:x}", Sha512::digest(self.origin.as_bytes())));
            let path = folder.join(format!("{escaped}.json"));
            let latest_path = folder.join("latest").join(format!("{escaped}.json"));
            if (self.offline || !self.refresh && fresh(&latest_path))
                && let Some(package) = read_json::<Package>(&latest_path)?
            {
                let matched = eligible(&package).then(|| package.clone());
                self.latest.insert(name.into(), package);
                if let Some(package) = matched {
                    return Ok(package);
                }
            }
            let cached = if self.offline || !self.refresh && fresh(&path) {
                read_json(&path)?
            } else {
                None
            };
            let packument = match cached {
                Some(value) => value,
                None => {
                    let bytes = self.get(&format!("{}/{escaped}", self.origin))?;
                    let packument: Packument = serde_json::from_slice(&bytes)?;
                    fs::create_dir_all(&folder)?;
                    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
                    std::io::Write::write_all(&mut file, &bytes)?;
                    file.persist(path)?;
                    if let Some(version) = packument.tags.get("latest") {
                        let package = packument.package(name, version)?;
                        fs::create_dir_all(latest_path.parent().unwrap())?;
                        write_json(&latest_path, &package)?;
                        self.latest.insert(name.into(), package);
                    }
                    packument
                }
            };
            self.metadata.insert(name.into(), packument);
        }
        let meta = &self.metadata[name];
        let latest = meta.tags.get("latest");
        let selected = meta
            .tags
            .get(spec)
            .or_else(|| {
                range.as_ref().and_then(|range| {
                    latest.filter(|v| satisfies(v, range)).or_else(|| {
                        meta.versions
                            .keys()
                            .filter_map(|key| {
                                let version = key.parse::<Version>().ok()?;
                                version.satisfies(range).then_some((version, key))
                            })
                            .max_by(|(a, _), (b, _)| a.cmp(b))
                            .map(|(_, key)| key)
                    })
                })
            })
            .ok_or_else(|| fail(format!("no registry version for {name}@{spec}")))?;
        meta.package(name, selected)
    }

    pub fn files(&mut self, package: &Package, shared: bool) -> Result<PathBuf> {
        let hash = package
            .dist
            .integrity
            .split_ascii_whitespace()
            .find_map(|s| s.strip_prefix("sha512-"))
            .ok_or_else(|| fail("package requires SHA-512 integrity"))?;
        let expected = STANDARD.decode(hash)?;
        if expected.len() != 64 {
            return Err(fail("invalid SHA-512 integrity"));
        }
        use std::fmt::Write;
        let mut key = String::with_capacity(128);
        for byte in &expected {
            write!(key, "{byte:02x}").unwrap();
        }
        let store = self.cache.join(if shared {
            "packages-hardlink"
        } else {
            "packages"
        });
        let dest = store.join(key);
        if dest.is_dir() {
            return Ok(dest);
        }
        let bytes = self.get(&package.dist.tarball)?;
        if Sha512::digest(&bytes)[..] != expected {
            return Err(fail(format!(
                "integrity check failed for {}",
                package.dist.tarball
            )));
        }
        fs::create_dir_all(&store)?;
        let staging = tempfile::tempdir_in(&store)?;
        unpack(&bytes, staging.path())?;
        match fs::rename(staging.path(), &dest) {
            Ok(()) => (),
            Err(_) if dest.is_dir() => (),
            Err(e) => return Err(e.into()),
        }
        Ok(dest)
    }

    fn get(&mut self, url: &str) -> Result<Vec<u8>> {
        if self.offline {
            return Err(fail(format!("offline cache miss for {url}")));
        }
        check_url(url)?;
        self.fetch(url, "application/vnd.npm.install-v1+json")
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn fetch(&mut self, url: &str, accept: &str) -> Result<Vec<u8>> {
        let client = match &mut self.client {
            Some(client) => client,
            slot @ None => slot.insert(Client::new(&std::ffi::CString::new(format!(
                "Accept: {accept}"
            ))?)?),
        };
        client.get(url)
    }

    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    fn fetch(&mut self, url: &str, accept: &str) -> Result<Vec<u8>> {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        let client = self.client.get_or_insert_with(|| {
            Client::config_builder()
                .tls_config(
                    TlsConfig::builder()
                        .provider(TlsProvider::NativeTls)
                        .root_certs(RootCerts::PlatformVerifier)
                        .build(),
                )
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_global(Some(Duration::from_secs(120)))
                .max_redirects(0)
                .build()
                .new_agent()
        });
        let mut response = client
            .get(url)
            .header("Accept", accept)
            .call()
            .map_err(|e| fail(format!("GET {url}: {e}")))?;
        if response.status() != 200 {
            return Err(fail(format!("GET {url}: HTTP {}", response.status())));
        }
        Ok(response
            .body_mut()
            .with_config()
            .limit(128 * 1024 * 1024)
            .read_to_vec()?)
    }
}

pub(crate) fn http_get(url: &str, accept: &str) -> Result<Vec<u8>> {
    check_url(url)?;
    if accept.bytes().any(|b| b.is_ascii_control()) {
        return Err(fail("invalid Accept header"));
    }
    Registry::new(false)?.fetch(url, accept)
}

fn fresh(path: &Path) -> bool {
    path.metadata()
        .and_then(|m| m.modified())
        .is_ok_and(|time| {
            SystemTime::now()
                .duration_since(time)
                .is_ok_and(|age| age < Duration::from_secs(60))
        })
}

impl Packument {
    fn package(&self, name: &str, version: &str) -> Result<Package> {
        let value = self
            .versions
            .get(version)
            .ok_or_else(|| fail(format!("missing metadata for {name}@{version}")))?;
        let package: Package = serde_json::from_str(value.get())?;
        if package.version != version || package.version.parse::<Version>().is_err() {
            return Err(fail(format!(
                "invalid version metadata for {name}@{version}"
            )));
        }
        Ok(package)
    }
}

fn check_url(url: &str) -> Result<()> {
    let Some((scheme, host)) = url.split_once("://") else {
        return Err(fail("registry URL must be HTTP(S)"));
    };
    if !matches!(scheme, "http" | "https")
        || host.is_empty()
        || url.bytes().any(|b| b.is_ascii_control())
    {
        return Err(fail("registry URL must be HTTP(S)"));
    }
    Ok(())
}

pub fn satisfies(version: &str, range: &Range) -> bool {
    version
        .parse::<Version>()
        .is_ok_and(|version| version.satisfies(range))
}

impl Package {
    pub fn supports_platform(&self) -> bool {
        fn matches_list(list: &[String], value: &str) -> bool {
            !list.iter().any(|s| s.strip_prefix('!') == Some(value))
                && (!list.iter().any(|s| !s.starts_with('!'))
                    || list.iter().any(|s| s == value || s == "any"))
        }
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            os => os,
        };
        let cpu = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            cpu => cpu,
        };
        let libc = if cfg!(target_env = "musl") {
            "musl"
        } else {
            "glibc"
        };
        matches_list(&self.os, os)
            && matches_list(&self.cpu, cpu)
            && (os != "linux" || matches_list(&self.libc, libc))
    }
}

fn unpack(bytes: &[u8], dest: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(bytes));
    let mut expanded = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let mut parts = path.components();
        if !matches!(parts.next(), Some(Component::Normal(_)))
            || !parts.clone().all(|p| matches!(p, Component::Normal(_)))
        {
            return Err(fail(format!(
                "invalid npm tarball path: {}",
                path.display()
            )));
        }
        let tail = parts.as_path();
        if tail.as_os_str().is_empty() && entry.header().entry_type().is_dir() {
            continue;
        }
        if tail.as_os_str().is_empty()
            || (!entry.header().entry_type().is_file() && !entry.header().entry_type().is_dir())
        {
            return Err(fail(format!(
                "unsupported npm tarball entry: {}",
                path.display()
            )));
        }
        check_relative(tail)?;
        if tail.components().any(|p| p.as_os_str() == "node_modules") {
            return Err(fail("bundled node_modules are not supported"));
        }
        let output = dest.join(tail);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(output)?;
        } else {
            expanded = expanded
                .checked_add(entry.size())
                .ok_or_else(|| fail("npm archive size overflow"))?;
            if expanded > 512 * 1024 * 1024 {
                return Err(fail("expanded npm archive exceeds 512 MiB"));
            }
            fs::create_dir_all(output.parent().unwrap())?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&output)?;
            io::copy(&mut entry, &mut file)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    &output,
                    fs::Permissions::from_mode(0o644 | (entry.header().mode()? & 0o111)),
                )?;
            }
        }
    }
    if !dest.join("package.json").is_file() {
        return Err(fail("npm tarball has no package.json"));
    }
    Ok(())
}
