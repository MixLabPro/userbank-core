//! Optional, local evidence of data returned by the CLI. A return does not
//! prove that a model relied on the text. Never store a prompt, query or body.
use crate::{
    access::Access,
    model::*,
    store::{atomic, Store},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_EVENTS: usize = 500;
const FILENAME: &str = "agentos-usage.json";

#[derive(Deserialize, Serialize)]
struct Event {
    item: String,
    revision: String,
    operation: String,
    client: String,
    at: i64,
}

fn key(store: &Store, id: &str) -> String {
    hash(format!("{}\0{id}", store.root.display()))
}
fn save(bank: &Store, events: &[Event]) -> Result<()> {
    let path = bank.root.join(FILENAME);
    if events.is_empty() {
        if path.is_symlink() {
            return Err("使用记录路径无效".into());
        }
        if path.try_exists().map_err(io)? {
            std::fs::remove_file(path).map_err(io)?;
        }
        Ok(())
    } else {
        atomic(
            &path,
            &serde_json::to_vec(events).map_err(|_| "记录保存失败")?,
        )
    }
}
fn recent(bank: &Store, days: u16) -> Result<Vec<Event>> {
    let path = bank.root.join(FILENAME);
    if days == 0 || !path.try_exists().map_err(io)? {
        return Ok(vec![]);
    }
    let mut items: Vec<Event> =
        serde_json::from_str(&read_file(&path)?).map_err(|_| "使用记录格式异常")?;
    let now = Utc::now().timestamp();
    items.retain(|e| (0..86400 * i64::from(days)).contains(&now.saturating_sub(e.at)));
    items.truncate(MAX_EVENTS);
    Ok(items)
}
/// Called under the bank lock. Diagnostics cannot make a read or write fail.
pub fn record(
    bank: &Store,
    store: &Store,
    operation: &str,
    client: &str,
    response: &Value,
) -> Result<()> {
    let days = Access::load(bank)?.usage_days;
    if days == 0 {
        return Ok(());
    }
    let mut events = recent(bank, days)?;
    let items = response["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(response));
    let at = Utc::now().timestamp();
    for item in items {
        if let (Some(id), Some(revision)) = (item["id"].as_str(), item["revision"].as_str()) {
            events.insert(
                0,
                Event {
                    item: key(store, id),
                    revision: revision.into(),
                    operation: operation.into(),
                    client: client.into(),
                    at,
                },
            );
        }
    }
    events.truncate(MAX_EVENTS);
    save(bank, &events)
}
pub fn configure(bank: &Store, days: u16) -> Result<()> {
    if !matches!(days, 0 | 7 | 30 | 90) {
        return Err("请选择有效保留期".into());
    }
    let _guard = bank.lock()?;
    let mut access = Access::load(bank)?;
    let events = recent(bank, days.min(access.usage_days))?;
    access.usage_days = days;
    save(bank, &events)?;
    atomic(
        &bank.root.join("agentos.json"),
        &serde_json::to_vec(&access).map_err(|_| "配置无效")?,
    )
}
pub fn history(bank: &Store, store: &Store, id: &str) -> Result<Value> {
    let _guard = bank.lock()?;
    let note = store.read(id)?;
    let item = key(store, id);
    let events = recent(bank, Access::load(bank)?.usage_days)?;
    let items:Vec<_>=events.iter().filter(|e|e.item==item).map(|e|
        json!({"operation":e.operation,"client":e.client,"at":e.at,"current":e.revision==store.cli_revision(&note.revision)})).collect();
    save(bank, &events)?;
    Ok(json!(items))
}
