//! Filesystem repository. A note is one atomically replaced document; old bytes
//! are immutable snapshots. Desktop and commands serialize through the same lock.
use crate::model::*;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::Builder;
use uuid::Uuid;

pub fn private_dir(dir: &Path) -> Result<()> {
    if !dir.try_exists().map_err(io)? {
        let mut options = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            options.mode(0o700);
        }
        if let Err(e) = options.create(dir) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(io(e));
            }
        }
    }
    if !dir.symlink_metadata().map_err(io)?.is_dir() {
        return Err("禁止将记忆目录重定向到其他位置".into());
    }
    Ok(())
}

pub fn atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    if dest.is_symlink() {
        return Err("拒绝写入符号链接".into());
    }
    let folder = dest.parent().ok_or("无效目标")?;
    let mut temp = Builder::new()
        .prefix(".agentos-")
        .tempfile_in(folder)
        .map_err(io)?;
    temp.as_file_mut().write_all(bytes).map_err(io)?;
    temp.as_file().sync_all().map_err(io)?;
    temp.persist(dest).map_err(|e| io(e.error))?;
    #[cfg(unix)]
    File::open(folder).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(())
}

#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
    pub project: Option<PathBuf>,
    pub(crate) binding: Option<String>,
}

fn valid_id(id: &str) -> Result<()> {
    if Uuid::try_parse(id).map(|u| u.to_string()).as_deref() != Ok(id) {
        return Err("无效记录编号".into());
    }
    Ok(())
}
impl Store {
    pub fn local() -> Result<Self> {
        Self::open(crate::access::home()?)
    }
    pub fn open(root: PathBuf) -> Result<Self> {
        private_dir(&root)?;
        for name in ["confirmed", "history", "memories", "withdrawn"] {
            private_dir(&root.join(name))?
        }
        Ok(Self {
            root,
            project: None,
            binding: None,
        })
    }
    // Personal clients retain the old byte revision. For projects only, a
    // command's optimistic token must expire on detach even if the bytes survive.
    pub fn cli_revision(&self, revision: &str) -> String {
        match &self.binding {
            Some(key) => hash(format!("{key}\0{revision}")),
            None => revision.to_owned(),
        }
    }
    fn file_lock(&self, wait: bool) -> Result<File> {
        let path = self.root.join("write.lock");
        if path.is_symlink() {
            return Err("存储锁异常".into());
        }
        let fd = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(io)?;
        if wait {
            fd.lock().map_err(io)?
        } else {
            let start = std::time::Instant::now();
            loop {
                match fd.try_lock() {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock) if start.elapsed().as_millis() < 120 => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => return Err("记忆库正忙".into()),
                }
            }
        }
        Ok(fd)
    }
    pub fn lock(&self) -> Result<File> {
        self.file_lock(true)
    }
    pub fn try_lock(&self) -> Result<File> {
        self.file_lock(false)
    }

    fn folder(&self, public: bool) -> PathBuf {
        if let Some(project) = self.project.as_ref().filter(|_| public) {
            return project.join("entries");
        }
        self.root.join("memories")
    }
    fn locate(&self, id: &str) -> Result<PathBuf> {
        valid_id(id)?;
        let name = format!("{id}.md");
        let shared = self.folder(true).join(&name);
        if shared.try_exists().map_err(io)? {
            Ok(shared)
        } else {
            Ok(self.folder(false).join(name))
        }
    }
    // Revocation is independent of disposable indexes and historical copies of
    // the Markdown + proof pair. A fresh share has a different revision.
    fn withdrawal(&self, id: &str, revision: &str) -> PathBuf {
        self.root
            .join("withdrawn")
            .join(hash(format!("{id}\0{revision}")))
    }
    fn revoke(&self, id: &str, revision: &str) -> Result<()> {
        if revision.len() == 64 && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            atomic(&self.withdrawal(id, revision), b"")?;
        }
        Ok(())
    }
    pub fn read(&self, id: &str) -> Result<Card> {
        let path = self.locate(id)?;
        let mut note = Card::decode(id, &read_file(&path)?)?;
        if note.status == "shared" {
            let confirmed = read_file(&self.root.join("confirmed").join(id)).ok();
            if confirmed.as_ref() != Some(&note.revision)
                || !path.starts_with(self.folder(true))
                || self
                    .withdrawal(id, &note.revision)
                    .try_exists()
                    .unwrap_or(true)
            {
                note.status = "private".into();
                note.details
                    .push(("暂停共享".into(), "当前文件与确认的版本不一致".into()));
            }
        }
        Ok(note)
    }
    pub fn public(&self, id: &str) -> Result<Card> {
        self.read(id)
            .ok()
            .filter(|n| n.status == "shared")
            .ok_or_else(|| "未找到可用的共享记录".to_string())
    }
    pub fn all(&self) -> Result<(Vec<Card>, Vec<String>)> {
        let mut ids = BTreeSet::new();
        let mut invalid = Vec::new();
        for dir in BTreeSet::from([self.folder(false), self.folder(true)]) {
            if !dir.try_exists().map_err(io)? {
                continue;
            }
            if dir.is_symlink() {
                return Err("记忆目录已改变".into());
            }
            for item in fs::read_dir(dir).map_err(io)? {
                let path = item.map_err(io)?.path();
                if path.extension().is_some_and(|ext| ext == "md") {
                    ids.insert(
                        path.file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }
        let mut found = Vec::new();
        for id in ids {
            match self.read(&id) {
                Ok(card) => found.push(card),
                Err(error) => invalid.push(format!("无法读取 {id}.md · {error}")),
            }
        }
        found.sort_by(|a, b| b.changed.cmp(&a.changed));
        Ok((found, invalid))
    }
    pub fn shared(&self) -> Result<Vec<Card>> {
        let mut visible = self.all()?.0;
        visible.retain(|c| c.status == "shared");
        Ok(visible)
    }
    fn version_folder(&self, id: &str) -> Result<PathBuf> {
        valid_id(id)?;
        let d = self.root.join("history").join(id);
        if d.is_symlink() {
            return Err("历史路径异常".into());
        }
        Ok(d)
    }
    pub fn history(&self, id: &str) -> Result<Vec<Card>> {
        let dir = self.version_folder(id)?;
        let mut versions = Vec::new();
        if dir.try_exists().map_err(io)? {
            for item in fs::read_dir(dir).map_err(io)? {
                let file = item.map_err(io)?.path();
                if file.extension().is_none_or(|v| v != "md") {
                    continue;
                }
                let note = Card::decode(id, &read_file(&file)?)?;
                if file.file_stem().and_then(|v| v.to_str()) != Some(&note.revision) {
                    return Err("历史内容校验未通过".into());
                }
                versions.push(note);
            }
        }
        versions.sort_unstable_by_key(|v| std::cmp::Reverse(v.changed.clone()));
        Ok(versions)
    }
    // Called with a writer lock. Invalidate the old seal before changing bytes:
    // an interrupted publish must fall back to private, never stale shared content.
    pub(crate) fn save(&self, card: &mut Card, base: Option<&str>) -> Result<()> {
        let original = self.locate(&card.id)?;
        let shared = card.status == "shared";
        let folder = self.folder(shared);
        if let Some(d) = &self.project {
            if shared {
                private_dir(d)?
            }
        }
        private_dir(&folder)?;
        let dest = folder.join(format!("{}.md", card.id));
        let proof = self.root.join("confirmed").join(&card.id);
        card.changed = now();
        card.source = "bank".to_owned();
        card.details.clear();
        card.path = format!("memories/{}.md", card.id);
        let output = card.encode()?;
        if let Some(expected) = base {
            let prev = read_file(&original)?;
            if hash(&prev) != expected {
                return Err("conflict：记录已经变化".into());
            }
            let dir = self.version_folder(&card.id)?;
            private_dir(&dir)?;
            let backup = dir.join(format!("{expected}.md"));
            if !backup.exists() {
                atomic(&backup, prev.as_bytes())?
            }
            if hash(read_file(&backup)?) != expected {
                return Err("无法核实历史快照".into());
            }
        } else if original.exists() || dest.exists() {
            return Err("新记录编号冲突".into());
        }
        if proof.try_exists().map_err(io)? {
            if let Ok(previous) = read_file(&proof) {
                self.revoke(&card.id, &previous)?;
            }
            crate::index::invalidate(self)?;
            fs::remove_file(&proof).map_err(io)?
        }
        atomic(&dest, output.as_bytes())?;
        if original != dest && base.is_some() {
            fs::remove_file(original).map_err(io)?
        }
        card.revision = hash(&output);
        if shared {
            atomic(&proof, card.revision.as_bytes())
                .map_err(|_| "内容已保存，但共享失败，请在界面确认".to_owned())?
        }
        Ok(())
    }
    /// The owner can permanently remove an already inactive record. Do not
    /// recursively remove a folder containing unrecognised user files.
    fn purge(&self, mut note: Card) -> Result<Card> {
        let dir = self.version_folder(&note.id)?;
        let history = self.history(&note.id)?;
        for version in &history {
            if version.status == "shared" {
                self.revoke(&note.id, &version.revision)?;
            }
        }
        for version in history {
            fs::remove_file(dir.join(format!("{}.md", version.revision))).map_err(io)?;
        }
        if dir.exists() && fs::read_dir(&dir).map_err(io)?.next().is_none() {
            fs::remove_dir(dir).map_err(io)?;
        }
        let path = self.locate(&note.id)?;
        if hash(read_file(&path)?) != note.revision {
            return Err("conflict：记录已经变化".into());
        }
        fs::remove_file(path).map_err(io)?;
        note.status = "deleted".into();
        Ok(note)
    }
    fn revise(&self, mut note: Card, mut input: Change) -> Result<Card> {
        input.content.validate()?;
        if input.links.len() > 40 || input.links.iter().any(|s| s.len() > 1024) {
            return Err("关联过多或过长".into());
        }
        let visibility = if input.shared { "shared" } else { "private" };
        if note.content == input.content
            && note.links == input.links
            && note.status == visibility
            && note.pinned == input.pinned
            && note.details.is_empty()
        {
            return Ok(note);
        }
        note.content = input.content;
        note.pinned = input.pinned;
        note.links = input.links;
        note.status = visibility.into();
        if input.op != "approve" {
            note.author = "user".into()
        }
        Ok(note)
    }
    fn approve(&self, mut proposal: Card, req: Change) -> Result<Card> {
        let base = proposal.revision.clone();
        match proposal.action.as_str() {
            "add" => {
                let mut added = self.revise(proposal, req)?;
                self.save(&mut added, Some(&base))?;
                Ok(added)
            }
            "edit" | "forget" => {
                let original = self.public(&proposal.target)?;
                if original.revision != proposal.base {
                    return Err("建议所基于的版本已过期".into());
                }
                let mut updated = if proposal.action == "edit" {
                    self.revise(original, req)?
                } else {
                    Card {
                        pinned: false,
                        status: "archived".into(),
                        ..original
                    }
                };
                updated.author = proposal.author.clone();
                updated.reason = proposal.reason.clone();
                self.save(&mut updated, Some(&proposal.base))?;
                proposal.status = "applied".into();
                self.save(&mut proposal, Some(&base))?;
                Ok(updated)
            }
            _ => Err("不支持的建议".into()),
        }
    }
    pub fn change_locked(&self, req: Change) -> Result<Card> {
        if req.op == "create" {
            let mut added = self.revise(
                Card {
                    id: Uuid::new_v4().to_string(),
                    ..Default::default()
                },
                req,
            )?;
            self.save(&mut added, None)?;
            return Ok(added);
        }
        let note = self.read(&req.id)?;
        if req.revision != note.revision {
            return Err("conflict：请先核对最新版本".into());
        }
        let base = note.revision.clone();
        let mut next = match (req.op.as_str(), note.status.as_str()) {
            ("delete", "archived" | "rejected") => return self.purge(note),
            ("approve", "pending") => return self.approve(note, req),
            ("edit", "shared" | "private") => {
                let changed = self.revise(note, req)?;
                if changed.encode()? == read_file(&self.locate(&changed.id)?)?
                    && changed.details.is_empty()
                {
                    return Ok(changed);
                }
                changed
            }
            ("archive", "shared" | "private") => Card {
                status: "archived".into(),
                pinned: false,
                ..note
            },
            ("restore", "archived") => Card {
                status: "private".into(),
                ..note
            },
            ("restore", "rejected") => Card {
                status: "pending".into(),
                ..note
            },
            ("reject", "pending") => Card {
                status: "rejected".into(),
                ..note
            },
            ("revert", "shared" | "private") => {
                let prev = self
                    .history(&req.id)?
                    .into_iter()
                    .find(|c| c.revision == req.version)
                    .ok_or("找不到原版本")?;
                Card {
                    content: prev.content,
                    links: prev.links,
                    pinned: false,
                    status: "private".into(),
                    author: "user".into(),
                    ..note
                }
            }
            _ => return Err("当前记录状态不支持此操作".into()),
        };
        self.save(&mut next, Some(&base))?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Change {
        Change {
            op: "create".into(),
            content: Content {
                kind: "decision".into(),
                title: "默认格式".into(),
                body: "首选 JSON。\n---\n保留原有格式。".into(),
                ..Default::default()
            },
            shared: true,
            ..Default::default()
        }
    }

    #[test]
    fn revoked_proof_cannot_be_replayed_even_after_rebuilding_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let bank = Store::open(dir.path().join("bank")).unwrap();
        let _guard = bank.lock().unwrap();
        let card = bank.change_locked(example()).unwrap();
        let file = bank.locate(&card.id).unwrap();
        let bytes = read_file(&file).unwrap();
        let proof = bank.root.join("confirmed").join(&card.id);
        assert_eq!(bank.public(&card.id).unwrap().content, card.content);
        let archive = Change {
            op: "archive".into(),
            id: card.id.clone(),
            revision: card.revision.clone(),
            ..Default::default()
        };
        bank.change_locked(archive).unwrap();
        atomic(&file, bytes.as_bytes()).unwrap();
        atomic(&proof, card.revision.as_bytes()).unwrap();
        assert!(bank.public(&card.id).is_err());
        assert!(crate::index::candidates(&bank, &["json"])
            .unwrap()
            .is_empty());
        let fresh = bank
            .change_locked(Change {
                op: "edit".into(),
                id: card.id.clone(),
                revision: card.revision.clone(),
                ..example()
            })
            .unwrap();
        assert_ne!(card.revision, fresh.revision);
        assert_eq!(bank.public(&card.id).unwrap().revision, fresh.revision);
    }

    #[test]
    fn writer_lock_excludes_a_second_writer_and_survives_close() {
        let dir = tempfile::tempdir().unwrap();
        let bank = Store::open(dir.path().join("bank")).unwrap();
        let lock = bank.lock().unwrap();
        assert!(bank.try_lock().is_err());
        drop(lock);
        assert!(bank.try_lock().is_ok());
    }

    #[test]
    fn archived_owner_purge_removes_only_record_and_verified_history() {
        let dir = tempfile::tempdir().unwrap();
        let bank = Store::open(dir.path().join("bank")).unwrap();
        let _guard = bank.lock().unwrap();
        let card = bank.change_locked(example()).unwrap();
        let op = |name: &str, c: &Card| Change {
            op: name.into(),
            id: c.id.clone(),
            revision: c.revision.clone(),
            ..Default::default()
        };
        assert!(bank.change_locked(op("delete", &card)).is_err());
        let archived = bank.change_locked(op("archive", &card)).unwrap();
        let other = bank.version_folder(&card.id).unwrap().join("user-note.txt");
        fs::write(&other, b"keep").unwrap();
        assert!(bank.change_locked(op("delete", &card)).is_err());
        bank.change_locked(op("delete", &archived)).unwrap();
        assert!(other.exists());
        assert!(bank.read(&card.id).is_err());
        assert!(bank.history(&card.id).unwrap().is_empty());
    }
}
