//! Disposable search accelerator. The index stores trigram postings and a digest,
//! never a second source of truth. A hit must pass the Markdown seal and the
//! ordinary term matcher. Missing, stale, or unreadable caches fall back to source.
use crate::{model::*, store::Store};
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};
use tempfile::NamedTempFile;

const FILE: &str = "agentos-search.sqlite3";

pub fn invalidate(store: &Store) -> Result<()> {
    let file = store.root.join(FILE);
    if file.is_symlink() {
        return Err("索引不能是链接".into());
    }
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(e)),
    }
}

fn query(path: &Path, stamp: &str, phrase: &str) -> Option<Vec<usize>> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.pragma_update(None, "trusted_schema", false).ok()?;
    let stored: String = db
        .query_row("SELECT digest FROM generation LIMIT 1", [], |r| r.get(0))
        .ok()?;
    if stored != stamp {
        return None;
    }
    let mut stmt = db
        .prepare("SELECT rowid FROM parts WHERE parts MATCH ?1 ORDER BY rowid")
        .ok()?;
    let rows = stmt.query_map([phrase], |r| r.get::<_, usize>(0)).ok()?;
    let mut visible = vec![];
    for row in rows {
        visible.push(row.ok()?.checked_sub(1)?);
    }
    Some(visible)
}

fn rebuild(store: &Store, file: &Path, stamp: &str, ids: &[(String, String)]) -> Option<()> {
    let tmp = NamedTempFile::new_in(&store.root).ok()?;
    let mut db = Connection::open(tmp.path()).ok()?;
    let tx = db.transaction().ok()?;
    tx.execute_batch(
        "CREATE TABLE generation(digest TEXT NOT NULL);
        CREATE VIRTUAL TABLE parts USING fts5(words,content='',tokenize='trigram');",
    )
    .ok()?;
    tx.execute("INSERT INTO generation VALUES(?1)", [stamp])
        .ok()?;
    {
        let mut insert = tx
            .prepare("INSERT INTO parts(rowid,words) VALUES(?1,?2)")
            .ok()?;
        for (i, (id, expected)) in ids.iter().enumerate() {
            let note = store.public(id).ok()?;
            if &note.revision != expected {
                return None;
            }
            insert
                .execute(rusqlite::params![i + 1, corpus(&note)])
                .ok()?;
        }
    }
    tx.commit().ok()?;
    db.close().ok()?;
    if file.is_symlink() {
        return None;
    }
    tmp.persist(file).ok()?;
    Some(())
}

pub fn corpus(note: &Card) -> String {
    let c = &note.content;
    format!("{}\n{}\n{}", c.title, c.body, c.project).to_lowercase()
}

// The caller holds the bank lock. Short terms still work through plain substring search.
pub fn candidates(store: &Store, terms: &[&str]) -> Result<Vec<Card>> {
    let phrases: Vec<_> = terms
        .iter()
        .filter(|w| w.chars().count() >= 3)
        .take(12)
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    if phrases.is_empty() {
        return store.shared();
    }
    let mut ids = Vec::new();
    for entry in fs::read_dir(store.root.join("confirmed")).map_err(io)? {
        let e = entry.map_err(io)?;
        if let Ok(proof) = read_file(&e.path()) {
            if proof.len() == 64 && proof.bytes().all(|b| b.is_ascii_hexdigit()) {
                ids.push((e.file_name().to_string_lossy().into_owned(), proof));
            }
        }
    }
    if ids.is_empty() {
        return Ok(vec![]);
    }
    ids.sort();
    let stamp = hash(json_bytes(&ids)?);
    let path = store.root.join(FILE);
    let phrase = phrases.join(" AND ");
    let select = || query(&path, &stamp, &phrase);
    let hits = select().or_else(|| {
        rebuild(store, &path, &stamp, &ids)?;
        select()
    });
    let Some(hits) = hits else {
        return store.shared();
    };
    let mut cards: Vec<_> = hits
        .into_iter()
        .filter_map(|i| {
            let (id, expected) = ids.get(i)?;
            store.public(id).ok().filter(|x| &x.revision == expected)
        })
        .collect();
    cards.sort_by(|a, b| b.changed.cmp(&a.changed));
    Ok(cards)
}
fn json_bytes(ids: &[(String, String)]) -> Result<Vec<u8>> {
    serde_json::to_vec(ids).map_err(|_| "无法计算索引版本".into())
}
