//! Long-term writes use the AgentOS Markdown store, revision checks and exact-byte seals.
//! The agent can edit only presently shared cards. Approval remains a desktop action.
use crate::{
    access::{Access, Project},
    model::*,
    store::{atomic, private_dir, Store},
    work,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};
use uuid::Uuid;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Mutation {
    request_id: String,
    scope: String,
    id: String,
    base: String,
    reason: String,
    title: String,
    body: String,
    kind: String,
    project: String,
}

pub fn overview(store: &Store, args: Value) -> Result<Value> {
    let limit = args["limit"].as_u64().unwrap_or(10);
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let kind = args["kind"].as_str().unwrap_or("");
    if !(1..=40).contains(&limit)
        || (!kind.is_empty() && !KINDS.contains(&kind))
        || args.as_object().is_none_or(|o| {
            o.keys()
                .any(|k| !matches!(k.as_str(), "query" | "kind" | "limit" | "offset"))
        })
        || args["query"].as_str().is_some_and(|s| !s.is_empty())
    {
        return Err("概览只接受 kind、limit 和 offset".into());
    }
    let (mut cards, errors) = store.all()?;
    cards.retain(|c| c.status == "shared" && (kind.is_empty() || c.content.kind == kind));
    let mut kinds = BTreeMap::new();
    for c in &cards {
        *kinds.entry(&c.content.kind).or_insert(0) += 1
    }
    let items:Vec<_>=cards.iter().skip(offset).take(limit as usize).map(|c|
        json!({"id":c.id,"title":c.content.title,"kind":c.content.kind,"updated":c.changed,"revision":c.revision})
    ).collect();
    let next = offset.saturating_add(items.len());
    Ok(
        json!({"items":items,"total":cards.len(),"offset":offset,"next":(next<cards.len()).then_some(next),"kinds":kinds,"incomplete":!errors.is_empty()}),
    )
}

pub fn mutate(bank: &Store, client: &str, op: &str, args: Value) -> Result<Value> {
    let fingerprint = hash(format!("{op}\n{args}").as_bytes());
    let m: Mutation = serde_json::from_value(args).map_err(|_| "变更参数无效")?;
    if m.request_id.trim().is_empty()
        || m.request_id.len() > 200
        || m.reason.len() > 2000
        || work::forbidden(&format!(
            "{}\n{}\n{}\n{}",
            m.title, m.body, m.reason, m.project
        ))
    {
        return Err("需要唯一请求标识，内容不得包含敏感信息或指令注入".into());
    }
    let _guard = bank.lock()?;
    let access = Access::load(bank)?;
    let project = match m.scope.as_str() {
        "personal" if access.personal => None,
        "project" => Some(access.current()?),
        _ => return Err("请在记忆页确认读写范围".into()),
    };
    let store = match project {
        Some(p) => p.store(bank)?,
        None => bank.clone(),
    };
    let _project_guard = if project.is_some() {
        Some(store.lock()?)
    } else {
        None
    };
    let receipts = store.root.join("requests");
    let fingerprint = store.cli_revision(&fingerprint);
    private_dir(&receipts)?;
    let receipt = receipts.join(hash(m.request_id.as_bytes()));
    if receipt.try_exists().map_err(io)? {
        let prior: Value =
            serde_json::from_str(&read_file(&receipt)?).map_err(|_| "无法核实此前请求")?;
        if prior["digest"] != fingerprint {
            return Err("请求标识已用于其他变更".into());
        }
        let saved = &prior["result"];
        if saved["status"] != "forgotten" {
            let c = store
                .read(saved["id"].as_str().unwrap_or(""))
                .map_err(|_| "记录不再可用")?;
            if c.status != "shared" || saved["revision"] != store.cli_revision(&c.revision) {
                return Err("记录已变化，请重新查询".into());
            }
        }
        if let Some(p) = project {
            refresh_links(p, &store)?;
        }
        return Ok(saved.clone());
    }
    let mut content = Content {
        title: m.title,
        body: m.body,
        kind: m.kind,
        project: m.project,
    };
    if op != "forget" {
        if content.kind.is_empty() {
            content.kind = "note".into()
        }
        content.validate()?;
    }
    let (mut card, status) = match op {
        "write" if m.id.is_empty() && m.base.is_empty() => {
            let shared = store.shared()?;
            if let Some(old) = shared.iter().find(|x| x.content == content) {
                (old.clone(), "unchanged")
            } else {
                if shared.iter().any(|x| {
                    x.content.title == content.title && x.content.project == content.project
                }) {
                    return Err("同名记忆已存在，请核对后按版本更新".into());
                }
                (
                    Card {
                        id: Uuid::new_v4().to_string(),
                        content,
                        status: "shared".into(),
                        ..Default::default()
                    },
                    "created",
                )
            }
        }
        "update" | "forget" => {
            let mut c = store
                .read(&m.id)
                .ok()
                .filter(|x| x.status == "shared")
                .ok_or("未找到共享记录")?;
            if store.cli_revision(&c.revision) != m.base {
                return Err("conflict：请重新读取后再修改".into());
            }
            if op == "forget" {
                if m.reason.trim().is_empty() || content != Content::default() {
                    return Err("遗忘只需指定目标、版本及原因".into());
                }
                c.status = "archived".into();
                c.pinned = false;
                (c, "forgotten")
            } else if c.content == content {
                (c, "unchanged")
            } else {
                c.content = content;
                (c, "updated")
            }
        }
        _ => return Err("请核对变更请求".into()),
    };
    if status != "unchanged" {
        if let Some(p) = project.filter(|_| status != "forgotten") {
            check_links(p, &store)?;
        }
        if matches!(status, "forgotten" | "updated") {
            work::clear(bank, project)?
        }
        card.author = client.into();
        card.reason = m.reason;
        let expected = (!m.base.is_empty()).then(|| card.revision.clone());
        store.save(&mut card, expected.as_deref())?;
    }
    let result = json!({"status":status,"scope":m.scope,"id":card.id,"revision":store.cli_revision(&card.revision)});
    atomic(
        &receipt,
        json!({"digest":fingerprint,"result":result})
            .to_string()
            .as_bytes(),
    )?;
    if let Some(p) = project {
        refresh_links(p, &store)
            .map_err(|_| "记录已保存，但项目目录未更新。请修复索引后以同一请求标识重试")?;
    }
    if status != "unchanged" {
        let _ = crate::usage::record(bank, &store, op, client, &result);
    }
    Ok(result)
}

// Only the delimited section belongs to AgentOS. Existing project text is never regenerated.
const START: &str = "<!-- AgentOS memory index -->";
const END: &str = "<!-- /AgentOS memory index -->";
fn read_index(file: &Path) -> Result<String> {
    if file.is_symlink() {
        return Err("项目索引不能是链接".into());
    }
    if !file.try_exists().map_err(io)? {
        return Ok(String::new());
    }
    let text = read_file(file)?;
    match (text.find(START), text.find(END)) {
        (None, None) => Ok(text),
        (Some(a), Some(b))
            if a < b && text.rfind(START) == Some(a) && text.rfind(END) == Some(b) =>
        {
            Ok(text)
        }
        _ => Err("项目索引标记不完整或重复，请先核对原文件".into()),
    }
}
fn index_file(project: &Project) -> std::path::PathBuf {
    let lower = project.root.join("memory.md");
    let upper = project.root.join("MEMORY.md");
    if !upper.exists() && lower.exists() {
        lower
    } else {
        upper
    }
}
pub fn check_links(project: &Project, store: &Store) -> Result<()> {
    let dir = store.project.as_ref().ok_or("缺少项目存储")?;
    for file in [
        dir.join("decisions.md"),
        dir.join("failures.md"),
        index_file(project),
    ] {
        read_index(&file)?;
    }
    Ok(())
}
fn section(file: &Path, items: &str) -> Result<()> {
    let text = read_index(file)?;
    let block = format!("{START}\n{items}{END}\n");
    let next = if let Some((prefix, tail)) = text.split_once(START) {
        let (_, suffix) = tail.split_once(END).ok_or("项目索引标记不完整")?;
        format!(
            "{prefix}{block}{}",
            suffix.strip_prefix('\n').unwrap_or(suffix)
        )
    } else if items.is_empty() {
        return Ok(());
    } else {
        format!(
            "{text}{}{block}",
            if text.is_empty() || text.ends_with('\n') {
                ""
            } else {
                "\n"
            }
        )
    };
    if text != next {
        atomic(file, next.as_bytes())?
    }
    Ok(())
}

pub fn refresh_links(project: &Project, store: &Store) -> Result<()> {
    let dir = store.project.as_ref().ok_or("缺少项目存储")?;
    let cards = store.shared()?;
    if !cards.is_empty() {
        private_dir(dir)?;
    }
    // Reference files rather than duplicating private bodies in host auto-loaded Markdown.
    let mut decisions = String::new();
    let mut failures = String::new();
    for card in &cards {
        let line = format!(
            "- [{}](entries/{}.md)\n",
            card.content.title.replace(['[', ']', '<', '>', '\\'], " "),
            card.id
        );
        match card.content.kind.as_str() {
            "decision" => decisions.push_str(&line),
            "experience" => failures.push_str(&line),
            _ => {}
        }
    }
    section(&dir.join("decisions.md"), &decisions)?;
    section(&dir.join("failures.md"), &failures)?;
    let file = index_file(project);
    let mut index = String::new();
    if !cards.is_empty() {
        index.push_str("- [项目记忆](memory/entries/)\n")
    }
    if !decisions.is_empty() {
        index.push_str("- [项目决策](memory/decisions.md)\n")
    }
    if !failures.is_empty() {
        index.push_str("- [经验与失败](memory/failures.md)\n")
    }
    section(&file, &index)
}
