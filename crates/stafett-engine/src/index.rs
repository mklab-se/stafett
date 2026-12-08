//! The index (`_index.json`): every live memory's frontmatter in one small
//! blob, so routing, reminders and check-ins never read every file. It is a
//! cache of the files: missing or unreadable, it is rebuilt from them.
//! Also here: reading, writing and archiving memory files.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use stafett_core::memory::valid_name;
use stafett_core::{Cond, Front, Kind, Memory, Repeat, StoreError};

use crate::Engine;
use crate::ops::OpError;

pub const INDEX_KEY: &str = "_index.json";
pub const ARCHIVE_PREFIX: &str = "archive/";

/// One memory as the index knows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<NaiveDate>,
    #[serde(default)]
    pub verbatim: bool,
    #[serde(default)]
    pub detail: bool,
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub updated: DateTime<Utc>,
    /// Who changed it last.
    #[serde(default)]
    pub last_harness: String,
    /// Length of the body in characters.
    #[serde(default)]
    pub size: usize,
}

impl Entry {
    pub fn of(m: &Memory) -> Self {
        let f: &Front = &m.front;
        Self {
            name: f.name.clone(),
            description: f.description.clone(),
            kind: f.kind,
            due: f.due,
            repeat: f.repeat,
            notice_days: f.notice_days,
            expires: f.expires,
            verbatim: f.verbatim,
            detail: f.detail,
            links: f.links.clone(),
            aliases: f.aliases.clone(),
            updated: f.updated,
            last_harness: m.log.last().map(|l| l.harness.clone()).unwrap_or_default(),
            size: m.body.chars().count(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Index {
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Changes since the curator last reorganized everything.
    #[serde(default)]
    pub changes_since_reorganize: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reorganized: Option<DateTime<Utc>>,
}

impl Index {
    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// The memory a name refers to: its own, or one that lists it as an
    /// earlier name.
    pub fn resolve(&self, name: &str) -> Option<&Entry> {
        self.get(name).or_else(|| {
            self.entries
                .iter()
                .find(|e| e.aliases.iter().any(|a| a == name))
        })
    }

    pub fn upsert(&mut self, entry: Entry) {
        self.entries.retain(|e| e.name != entry.name);
        self.entries.push(entry);
        self.entries.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub fn remove(&mut self, name: &str) {
        self.entries.retain(|e| e.name != name);
    }
}

fn store_err(e: StoreError) -> OpError {
    OpError::Store(e.to_string())
}

pub fn key_of(name: &str) -> String {
    format!("{name}.md")
}

impl Engine {
    /// The index, rebuilt from the files when missing or unreadable.
    pub async fn index(&self) -> Result<Index, OpError> {
        if let Some(stored) = self.store.get(INDEX_KEY).await.map_err(store_err)?
            && let Ok(index) = serde_json::from_slice::<Index>(&stored.bytes)
        {
            return Ok(index);
        }
        let index = self.rebuild_index().await?;
        self.store
            .put(
                INDEX_KEY,
                &serde_json::to_vec_pretty(&index).unwrap_or_default(),
                Cond::Any,
            )
            .await
            .map_err(store_err)?;
        Ok(index)
    }

    /// Read every memory file and index it.
    pub async fn rebuild_index(&self) -> Result<Index, OpError> {
        let mut index = Index::default();
        for key in self.store.list("").await.map_err(store_err)? {
            let Some(name) = key.strip_suffix(".md") else {
                continue;
            };
            if name.contains('/') || !valid_name(name) {
                continue;
            }
            if let Some((m, _)) = self.read_file(name).await? {
                index.upsert(Entry::of(&m));
            }
        }
        Ok(index)
    }

    /// Change the index with `f`, retrying when another writer got there
    /// first.
    pub async fn update_index(&self, f: impl Fn(&mut Index)) -> Result<Index, OpError> {
        for _ in 0..5 {
            let (mut index, cond) = match self.store.get(INDEX_KEY).await.map_err(store_err)? {
                Some(stored) => match serde_json::from_slice::<Index>(&stored.bytes) {
                    Ok(i) => (i, Cond::IfMatch(stored.etag)),
                    Err(_) => (self.rebuild_index().await?, Cond::IfMatch(stored.etag)),
                },
                None => (self.rebuild_index().await?, Cond::IfNoneMatch),
            };
            f(&mut index);
            let bytes = serde_json::to_vec_pretty(&index).unwrap_or_default();
            match self.store.put(INDEX_KEY, &bytes, cond).await {
                Ok(_) => return Ok(index),
                Err(StoreError::Conflict) => continue,
                Err(e) => return Err(store_err(e)),
            }
        }
        Err(OpError::Store(
            "the index kept changing; try again in a moment".into(),
        ))
    }

    /// A memory file and its version, by its exact name.
    pub async fn read_file(&self, name: &str) -> Result<Option<(Memory, String)>, OpError> {
        if !valid_name(name) {
            return Ok(None);
        }
        let Some(stored) = self.store.get(&key_of(name)).await.map_err(store_err)? else {
            return Ok(None);
        };
        let text = String::from_utf8_lossy(&stored.bytes);
        match Memory::parse(&text) {
            Ok(m) => Ok(Some((m, stored.etag))),
            Err(e) => {
                tracing::warn!(name, error = %e, "unreadable memory file");
                Ok(None)
            }
        }
    }

    /// A memory by name or earlier name.
    pub async fn read(&self, index: &Index, name: &str) -> Result<Option<Memory>, OpError> {
        let name = index.resolve(name).map_or(name, |e| e.name.as_str());
        Ok(self.read_file(name).await?.map(|(m, _)| m))
    }

    /// Write a memory file (conditioned on `cond`) and index it.
    pub async fn write(&self, m: &Memory, cond: Cond) -> Result<(), OpError> {
        let name = m.name().to_string();
        if !valid_name(&name) {
            return Err(OpError::Bad(format!("'{name}' is not a valid memory name")));
        }
        self.store
            .put(&key_of(&name), m.render().as_bytes(), cond)
            .await
            .map_err(|e| match e {
                StoreError::Conflict => OpError::Conflict(name.clone()),
                e => store_err(e),
            })?;
        let entry = Entry::of(m);
        self.update_index(move |i| i.upsert(entry.clone())).await?;
        Ok(())
    }

    /// Move a memory to the archive (nothing is hard deleted).
    pub async fn archive(&self, name: &str) -> Result<bool, OpError> {
        let Some(stored) = self.store.get(&key_of(name)).await.map_err(store_err)? else {
            return Ok(false);
        };
        let stamp = self.now().format("%Y%m%dt%H%M%Sz");
        self.store
            .put(
                &format!("{ARCHIVE_PREFIX}{name}-{stamp}.md"),
                &stored.bytes,
                Cond::Any,
            )
            .await
            .map_err(store_err)?;
        self.store.delete(&key_of(name)).await.map_err(store_err)?;
        let name = name.to_string();
        self.update_index(move |i| i.remove(&name)).await?;
        Ok(true)
    }
}
