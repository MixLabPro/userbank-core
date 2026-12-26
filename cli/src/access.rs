//! The desktop grants roots. Model-supplied paths, labels and client names never grant access.
use crate::{
    model::*,
    store::{private_dir, Store},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Default, Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Access {
    pub personal: bool,
    pub usage_days: u16,
    pub projects: Vec<Project>,
}
#[derive(Deserialize, Serialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub generation: String,
    pub root: PathBuf,
    #[serde(default)]
    pub additional: Vec<PathBuf>,
}

/// Normalize Windows verbatim drive paths before comparing them with the
/// absolute paths passed by Node and CLI clients. Never resolve a directory by name.
pub fn physical(p: &Path) -> std::io::Result<PathBuf> {
    let resolved = p.canonicalize()?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(prefix)) = resolved.components().next() {
            let mut plain = match prefix.kind() {
                Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
                Prefix::VerbatimUNC(server, share) => PathBuf::from(r"\\").join(server).join(share),
                _ => return Ok(resolved),
            };
            plain.extend(resolved.components().skip(2));
            return Ok(plain);
        }
    }
    Ok(resolved)
}

/// An explicit isolated bank must never fall through to the OS account's
/// native data, even on Windows where HOME does not select the known folders.
pub fn profile() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTOS_MEMORY_HOME") {
        let dir = PathBuf::from(path);
        if !dir.is_absolute() {
            return Err("记忆目录无效".into());
        }
        return dir
            .parent()
            .ok_or_else(|| "主目录无效".to_string())
            .and_then(|p| physical(p).map_err(io));
    }
    let dir = dirs::home_dir().ok_or("找不到主目录")?;
    physical(&dir).map_err(io)
}

pub fn home() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTOS_MEMORY_HOME") {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("记忆目录无效".into());
        }
        return Ok(path);
    }
    Ok(dirs::home_dir().ok_or("找不到主目录")?.join(".userbank"))
}

impl Access {
    pub fn load(bank: &Store) -> Result<Self> {
        let p = bank.root.join("agentos.json");
        if !p.try_exists().map_err(io)? {
            return Ok(Self::default());
        }
        serde_json::from_str(&read_file(&p)?)
            .map_err(|_| "接入设置损坏，请在 AgentOS 重新核对授权".into())
    }

    pub fn current(&self) -> Result<&Project> {
        let cwd = physical(&std::env::current_dir().map_err(io)?).map_err(io)?;
        let mut matches = self.projects.iter().filter(|p| {
            p.roots()
                .any(|root| cwd.starts_with(root) && physical(root).is_ok_and(|path| path == *root))
        });
        let p = matches.next().ok_or("当前目录未绑定项目")?;
        if matches.next().is_some() || !p.valid() {
            return Err("项目绑定不明确或已过期".into());
        }
        Ok(p)
    }
}
impl Project {
    pub fn roots(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.root).chain(&self.additional)
    }

    pub fn valid(&self) -> bool {
        !self.id.trim().is_empty()
            && !self.generation.is_empty()
            && self.root.is_dir()
            && physical(&self.root).is_ok_and(|p| p == self.root)
    }
    pub fn key(&self) -> String {
        hash(format!("{}\0{}\0{}", self.id, self.root.display(), self.generation).as_bytes())
    }
    // Stable local history and sharing seals are separate from the revocable work session.
    pub fn store(&self, bank: &Store) -> Result<Store> {
        if !self.valid() {
            return Err("项目已移除或未完成授权".into());
        }
        let local = bank.root.join("projects");
        private_dir(&local)?;
        let mut store = Store::open(local.join(hash(
            format!("{}\0{}", self.id, self.root.display()).as_bytes(),
        )))?;
        let dir = self.root.join("memory");
        for p in [&dir, &dir.join("entries")] {
            if p.is_symlink() || (p.exists() && !p.is_dir()) {
                return Err("项目记忆路径无效".into());
            }
        }
        store.project = Some(dir);
        store.binding = Some(self.key());
        Ok(store)
    }
}

pub fn same_directory(p: &Path) -> bool {
    p.is_absolute()
        && physical(p)
            .ok()
            .zip(std::env::current_dir().and_then(|c| physical(&c)).ok())
            .is_some_and(|(a, b)| a == b)
}
