//! Public wire types and the userbank-1 interchange format.
//! Decode the header as data: there is no YAML tag resolver and no executable metadata.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

pub type Result<T> = std::result::Result<T, String>;
pub const MAX_BODY: usize = 65536;
pub const MAX_FILE: u64 = 1 << 20;
pub const KINDS: [&str; 7] = [
    "note",
    "decision",
    "method",
    "experience",
    "preference",
    "identity",
    "goal",
];

pub fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub fn io(error: std::io::Error) -> String {
    format!("本地存储不可用 ({:?})", error.kind())
}
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}
pub fn read_file(path: &Path) -> Result<String> {
    let meta = path.symlink_metadata().map_err(io)?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return Err("仅支持不超过 1 MB 的普通文件".into());
    }
    let mut buf = String::with_capacity(meta.len() as usize);
    let size = File::open(path)
        .map_err(io)?
        .take(MAX_FILE + 1)
        .read_to_string(&mut buf)
        .map_err(io)?;
    if size as u64 > MAX_FILE {
        return Err("文件过大".into());
    }
    Ok(buf)
}

#[derive(Clone, PartialEq, Default, Serialize, Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Content {
    pub kind: String,
    pub title: String,
    pub project: String,
    pub body: String,
}
impl Content {
    pub fn validate(&mut self) -> Result<()> {
        for (s, max) in [(&mut self.project, 80), (&mut self.title, 120)] {
            *s = s.trim().into();
            if s.chars().any(char::is_control) || s.chars().count() > max {
                return Err("标题或项目名过长或含控制字符".into());
            }
        }
        self.body = self.body.trim().into();
        if self.body.contains('\0')
            || self.body.is_empty()
            || self.body.len() > MAX_BODY
            || self.title.is_empty()
        {
            return Err("请填写标题和正文，正文限 64 KB".into());
        }
        if !KINDS.contains(&self.kind.as_str()) {
            return Err("不支持的记忆分类".into());
        }
        Ok(())
    }
}
#[derive(Default, Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Card {
    #[serde(flatten)]
    pub content: Content,
    pub id: String,
    pub revision: String,
    pub changed: String,
    pub status: String,
    pub pinned: bool,
    pub links: Vec<String>,
    pub author: String,
    pub action: String,
    pub base: String,
    pub target: String,
    pub reason: String,
    pub source: String,
    pub path: String,
    pub details: Vec<(String, String)>,
}

pub fn frontmatter(text: &str) -> Result<(Value, &str)> {
    let (top, body) = text
        .strip_prefix("---\n")
        .and_then(|x| x.split_once("\n---\n"))
        .ok_or("缺少元数据")?;
    let mut map = serde_json::Map::new();
    for row in top.lines().filter(|l| !l.trim().is_empty()) {
        let (name, value) = row.split_once(':').ok_or("元数据行缺少字段名")?;
        let raw = value.trim();
        let v = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) if !raw.starts_with(['[', '{', '"']) => json!(raw),
            _ => return Err("元数据无法解析".into()),
        };
        if map.insert(name.trim().to_owned(), v).is_some() {
            return Err("元数据字段重复".into());
        }
    }
    Ok((Value::Object(map), body.trim()))
}
impl Card {
    // Persist just the exchange fields. Status alone is never proof of sharing.
    pub fn encode(&self) -> Result<String> {
        let mut lines = vec!["---".into(), "schema: userbank-1".into()];
        for (k, v) in json!(self).as_object().ok_or("序列化失败")? {
            if !matches!(
                k.as_str(),
                "source" | "details" | "body" | "revision" | "path"
            ) {
                lines.push(format!("{k}: {v}"))
            }
        }
        lines.extend(["---\n".into(), self.content.body.clone(), String::new()]);
        let md = lines.join("\n");
        if md.len() > MAX_FILE as usize {
            return Err("记忆记录超出限制".into());
        }
        Ok(md)
    }
    pub fn decode(id: &str, bytes: &str) -> Result<Self> {
        let clean = bytes.replace("\r\n", "\n");
        let (mut head, body) = frontmatter(&clean)?;
        if head["schema"] != "userbank-1" || head["id"] != id || !head["links"].is_array() {
            return Err("文件编号、格式或关系无效".into());
        }
        head["body"] = json!(body);
        let mut note: Self = serde_json::from_value(head).map_err(|_| "不支持的记忆结构")?;
        if !matches!(
            note.status.as_str(),
            "private" | "shared" | "pending" | "rejected" | "applied" | "archived"
        ) {
            return Err("记忆状态异常".into());
        }
        note.content.validate()?;
        note.revision = hash(bytes);
        note.source = "bank".into();
        note.path = format!("memories/{id}.md");
        note.details.clear();
        Ok(note)
    }
    pub fn public_data(&self, full: bool) -> Value {
        let mut data = json!({"id":self.id,"title":self.content.title,"project":self.content.project,
          "kind":self.content.kind,"updated":self.changed,"revision":self.revision,"pinned":self.pinned});
        if full {
            data["body"] = json!(self.content.body)
        } else {
            data["excerpt"] = json!(self.content.body.chars().take(220).collect::<String>())
        }
        data
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Change {
    pub op: String,
    pub revision: String,
    pub id: String,
    pub version: String,
    pub shared: bool,
    pub pinned: bool,
    pub links: Vec<String>,
    pub content: Content,
}
