//! Argument parser and restricted read/write surface for human and agent clients.
use crate::{access::Access, durable, model::*, store::Store, work};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Suggestion {
    action: String,
    target: String,
    base: String,
    reason: String,
    kind: String,
    body: String,
    title: String,
    project: String,
}

fn propose(bank: &Store, client: &str, data: Value) -> Result<Value> {
    let s: Suggestion = serde_json::from_value(data).map_err(|_| "无效的建议字段")?;
    if s.reason.chars().count() > 500
        || work::forbidden(&format!(
            "{}\n{}\n{}\n{}",
            s.body, s.title, s.project, s.reason
        ))
    {
        return Err("请检查建议内容".into());
    }
    let _lock = bank.lock()?;
    let mut content = match s.action.as_str() {
        "add" if s.base.is_empty() && s.target.is_empty() => Content {
            kind: "note".into(),
            ..Default::default()
        },
        "edit" | "forget" => {
            let note = bank.public(&s.target)?;
            if note.revision != s.base {
                return Err("请基于最新共享版本提出建议".into());
            }
            note.content
        }
        _ => return Err("建议操作或目标不正确".into()),
    };
    if s.action == "forget" {
        if s.reason.trim().is_empty()
            || ![&s.body, &s.title, &s.kind, &s.project]
                .iter()
                .all(|v| v.is_empty())
        {
            return Err("遗忘建议只接受原因和目标版本".into());
        }
    } else {
        if !s.kind.is_empty() {
            content.kind = s.kind
        }
        if !s.title.is_empty() {
            content.title = s.title
        }
        if !s.project.is_empty() {
            content.project = s.project
        }
        content.body = s.body;
        content.validate()?;
    }
    let mut new = Card {
        content,
        action: s.action,
        target: s.target,
        base: s.base,
        reason: s.reason,
        author: client.into(),
        status: "pending".into(),
        id: uuid::Uuid::new_v4().to_string(),
        ..Card::default()
    };
    let duplicate = bank.all()?.0.into_iter().find(|n| {
        n.status == "pending"
            && n.action == new.action
            && n.target == new.target
            && n.base == new.base
            && n.content == new.content
            && n.author == client
            && n.reason == new.reason
    });
    if let Some(n) = duplicate {
        new = n
    } else {
        bank.save(&mut new, None)?
    }
    Ok(json!({"id":new.id,"status":"pending","message":"已送至 UserBank 待确认，尚未更改共享记忆"}))
}
#[derive(Default)]
struct Filter {
    pinned: bool,
    tag: String,
    kind: String,
    words: Vec<String>,
    limit: Option<usize>,
    offset: usize,
}
impl Filter {
    fn parse(cmd: &str, values: &[String]) -> Result<Self> {
        let mut f = Self::default();
        match cmd {
            "prime" | "context" if values.len() <= 1 => {
                f.tag = values.first().cloned().unwrap_or_default();
                f.limit = Some(6);
                f.pinned = f.tag.trim().is_empty();
            }
            "goals" if values.is_empty() => f.kind = "goal".into(),
            "overview" | "search" => {
                let mut it = values.iter();
                while let Some(v) = it.next() {
                    match v.as_str() {
                        "--limit" | "--offset" => {
                            let n = it
                                .next()
                                .and_then(|x| x.parse().ok())
                                .ok_or("分页参数错误")?;
                            if v == "--limit" {
                                f.limit = Some(n)
                            } else {
                                f.offset = n
                            }
                        }
                        "--kind" => f.kind = it.next().ok_or("缺少分类")?.clone(),
                        "--project" if cmd == "search" => {
                            f.tag = it.next().ok_or("缺少标签")?.clone()
                        }
                        "--pinned" if cmd == "search" => f.pinned = true,
                        "--" if cmd == "search" => {
                            f.words.extend(it.cloned());
                            break;
                        }
                        _ if cmd == "search" && !v.starts_with("--") => f.words.push(v.clone()),
                        _ => return Err("未知筛选参数".into()),
                    }
                }
            }
            _ => return Err("请运行 memory help 查看命令".into()),
        }
        if f.words.join(" ").len() > 1024
            || f.tag.len() > 512
            || f.limit.is_some_and(|n| !(1..=40).contains(&n))
            || (!f.kind.is_empty() && !KINDS.contains(&f.kind.as_str()))
        {
            return Err("无效筛选条件".into());
        }
        Ok(f)
    }
    fn query(self, bank: &Store) -> Result<Value> {
        let phrase = self.words.join(" ").to_lowercase();
        let terms: Vec<_> = phrase.split_whitespace().collect();
        let mut matches = crate::index::candidates(bank, &terms)?;
        let tag = self.tag.trim().to_lowercase();
        matches.retain(|n| {
            let body = &n.content;
            let fields = crate::index::corpus(n);
            (!self.pinned || n.pinned)
                && (self.kind.is_empty() || self.kind == body.kind)
                && (tag.is_empty() || tag == body.project.to_lowercase())
                && terms.iter().all(|w| fields.contains(w))
        });
        // The repository already supplies descending update time as the stable tie-breaker.
        matches.sort_by_cached_key(|n| {
            let title = n.content.title.to_lowercase();
            std::cmp::Reverse((
                terms.iter().filter(|w| title.contains(**w)).count(),
                n.pinned,
            ))
        });
        let n = self.limit.unwrap_or(if self.pinned { 6 } else { 10 });
        let page: Vec<_> = matches
            .iter()
            .skip(self.offset)
            .take(n)
            .map(|n| n.public_data(false))
            .collect();
        Ok(json!({"offset":self.offset,"total":matches.len(),"items":page}))
    }
}

pub fn cli(args: &[String]) -> Result<()> {
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    if matches!(cmd, "help" | "--help" | "-h") {
        println!("UserBank · memory <command> [--scope personal|project]\n  prime / context [项目标签] · goals\n  overview [--kind 类型] [--limit 数量] [--offset 偏移]\n  search [关键词] [--project 标签] [--kind 类型] [--pinned] [--limit 数量] [--offset 偏移]\n  read <id>\n  write / update / forget / propose  # stdin JSON，直接变更必须指定 scope、request_id\n  hook codex | claude | agy  # stdin JSON，失败时静默返回空对象");
        return Ok(());
    }
    let bank = Store::local()?;
    let origin = std::env::var("USERBANK_CLIENT").unwrap_or_default();
    let client = match origin.as_str() {
        "codex" | "claude" | "agy" => &origin,
        _ => "cli",
    };
    let data = if matches!(cmd, "propose" | "write" | "update" | "forget") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() as u64 > MAX_FILE || args.len() != 1 {
            return Err("请通过标准输入传入 JSON".into());
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| "请输入 JSON 对象")?;
        if cmd == "propose" {
            propose(&bank, client, v)?
        } else {
            durable::mutate(&bank, client, cmd, v)?
        }
    } else {
        let _guard = bank.lock()?;
        let mut values = args[1..].to_vec();
        let mut store = bank.clone();
        if let Some(i) = values
            .iter()
            .take_while(|s| s.as_str() != "--")
            .position(|s| s == "--scope")
        {
            match values.get(i + 1).map(String::as_str) {
                Some("personal") => {}
                Some("project") => store = Access::load(&bank)?.current()?.store(&bank)?,
                _ => return Err("范围无效".into()),
            }
            values.drain(i..i + 2);
        }
        let mut result = if cmd == "read" && values.len() == 1 {
            store.public(&values[0])?.public_data(true)
        } else {
            let filter = Filter::parse(cmd, &values)?;
            if cmd == "overview" {
                durable::overview(
                    &store,
                    json!({"kind":filter.kind,"limit":filter.limit,"offset":filter.offset}),
                )?
            } else {
                filter.query(&store)?
            }
        };
        if store.project.is_some() {
            let bind = |v: &mut Value| {
                if let Some(revision) = v["revision"].as_str() {
                    v["revision"] = json!(store.cli_revision(revision));
                }
            };
            if let Some(items) = result["items"].as_array_mut() {
                items.iter_mut().for_each(bind);
            } else {
                bind(&mut result);
            }
        }
        let _ = crate::usage::record(&bank, &store, cmd, client, &result);
        result
    };
    println!("{data:#}");
    Ok(())
}
