//! Projects, chats, runs and settings, kept in one SQLite file.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::agent::{AgentKind, Totals};
use crate::transcript::Block;

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: i64,
    pub path: PathBuf,
}

impl Project {
    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chat {
    pub id: i64,
    pub project_id: i64,
    pub agent: AgentKind,
    pub title: String,
    /// The CLI's session ID, once it has given one.
    pub session_id: Option<String>,
    /// The CLI's running totals after the last run.
    pub totals: Totals,
    /// Seconds since 1970.
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub chat_id: i64,
    pub agent: AgentKind,
    pub model: String,
    pub task: String,
    pub started_at: i64,
    pub duration_ms: u64,
    pub ok: bool,
    /// `None` when the CLI reported no usage.
    pub usage: Option<Totals>,
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

pub struct Store(Connection);

const SCHEMA: &str = "
    PRAGMA foreign_keys = ON;
    CREATE TABLE IF NOT EXISTS projects (
        id INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE
    );
    CREATE TABLE IF NOT EXISTS chats (
        id INTEGER PRIMARY KEY,
        project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        agent TEXT NOT NULL,
        title TEXT NOT NULL,
        session_id TEXT,
        totals TEXT NOT NULL DEFAULT '{\"input\":0,\"cached\":0,\"output\":0,\"cost\":null}',
        transcript TEXT NOT NULL DEFAULT '[]',
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS runs (
        id INTEGER PRIMARY KEY,
        chat_id INTEGER NOT NULL,
        agent TEXT NOT NULL,
        model TEXT NOT NULL,
        task TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        duration_ms INTEGER NOT NULL,
        ok INTEGER NOT NULL,
        usage TEXT
    );
    CREATE TABLE IF NOT EXISTS settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
";

impl Store {
    pub fn open(file: &Path) -> Result<Self> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        Self::with(Connection::open(file).context("Couldn't open the history database")?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(connection: Connection) -> Result<Self> {
        connection.execute_batch(SCHEMA)?;
        Ok(Self(connection))
    }

    /// Adds the folder, or returns the project already there.
    pub fn add_project(&self, path: &Path) -> Result<Project> {
        let text = path
            .to_str()
            .context("The folder's name isn't valid text")?;
        self.0
            .execute("INSERT OR IGNORE INTO projects (path) VALUES (?1)", [text])?;
        let id = self
            .0
            .query_row("SELECT id FROM projects WHERE path = ?1", [text], |row| {
                row.get(0)
            })?;
        Ok(Project {
            id,
            path: path.to_owned(),
        })
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        let mut query = self
            .0
            .prepare("SELECT id, path FROM projects ORDER BY id")?;
        let rows = query.query_map([], |row| {
            Ok(Project {
                id: row.get(0)?,
                path: PathBuf::from(row.get::<_, String>(1)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_chat(&self, project_id: i64, agent: AgentKind, title: &str) -> Result<i64> {
        self.0.execute(
            "INSERT INTO chats (project_id, agent, title, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![project_id, agent.id(), title, now()],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    /// Newest first.
    pub fn chats(&self) -> Result<Vec<Chat>> {
        let mut query = self.0.prepare(
            "SELECT id, project_id, agent, title, session_id, totals, updated_at
             FROM chats ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = query.query_map([], |row| {
            Ok(Chat {
                id: row.get(0)?,
                project_id: row.get(1)?,
                agent: AgentKind::from_id(&row.get::<_, String>(2)?).unwrap_or_default(),
                title: row.get(3)?,
                session_id: row.get(4)?,
                totals: serde_json::from_str(&row.get::<_, String>(5)?).unwrap_or_default(),
                updated_at: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn transcript(&self, chat_id: i64) -> Result<Vec<Block>> {
        let text: Option<String> = self
            .0
            .query_row(
                "SELECT transcript FROM chats WHERE id = ?1",
                [chat_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.map_or_else(|| Ok(Vec::new()), |text| serde_json::from_str(&text))?)
    }

    pub fn save_chat(
        &self,
        chat_id: i64,
        session_id: Option<&str>,
        totals: Totals,
        transcript: &[Block],
    ) -> Result<()> {
        self.0.execute(
            "UPDATE chats SET session_id = ?2, totals = ?3, transcript = ?4, updated_at = ?5
             WHERE id = ?1",
            params![
                chat_id,
                session_id,
                serde_json::to_string(&totals)?,
                serde_json::to_string(transcript)?,
                now()
            ],
        )?;
        Ok(())
    }

    pub fn add_run(&self, run: &RunRecord) -> Result<()> {
        let usage = run
            .usage
            .map(|usage| serde_json::to_string(&usage))
            .transpose()?;
        self.0.execute(
            "INSERT INTO runs (chat_id, agent, model, task, started_at, duration_ms, ok, usage)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                run.chat_id,
                run.agent.id(),
                run.model,
                run.task,
                run.started_at,
                run.duration_ms as i64,
                run.ok,
                usage
            ],
        )?;
        Ok(())
    }

    /// Runs started at or after `since`, newest first.
    pub fn runs_since(&self, since: i64) -> Result<Vec<RunRecord>> {
        let mut query = self.0.prepare(
            "SELECT chat_id, agent, model, task, started_at, duration_ms, ok, usage
             FROM runs WHERE started_at >= ?1 ORDER BY started_at DESC, id DESC",
        )?;
        let rows = query.query_map([since], |row| {
            Ok(RunRecord {
                chat_id: row.get(0)?,
                agent: AgentKind::from_id(&row.get::<_, String>(1)?).unwrap_or_default(),
                model: row.get(2)?,
                task: row.get(3)?,
                started_at: row.get(4)?,
                duration_ms: row.get::<_, i64>(5)? as u64,
                ok: row.get(6)?,
                usage: row
                    .get::<_, Option<String>>(7)?
                    .and_then(|text| serde_json::from_str(&text).ok()),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.0.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
            [key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chats_and_runs_come_back() {
        let store = Store::in_memory().unwrap();
        let project = store.add_project(Path::new("/work/lemon-cart")).unwrap();
        assert_eq!(store.add_project(&project.path).unwrap(), project);
        assert_eq!(project.name(), "lemon-cart");

        let chat = store
            .add_chat(project.id, AgentKind::Claude, "Fix")
            .unwrap();
        let blocks = vec![Block::User { text: "Fix".into() }];
        store
            .save_chat(chat, Some("abc"), Totals::default(), &blocks)
            .unwrap();
        assert_eq!(store.transcript(chat).unwrap(), blocks);
        assert_eq!(store.chats().unwrap()[0].session_id.as_deref(), Some("abc"));

        let run = RunRecord {
            chat_id: chat,
            agent: AgentKind::Claude,
            model: "m".into(),
            task: "Fix".into(),
            started_at: 100,
            duration_ms: 5,
            ok: true,
            usage: None,
        };
        store.add_run(&run).unwrap();
        assert_eq!(store.runs_since(100).unwrap(), [run]);
        assert!(store.runs_since(101).unwrap().is_empty());
    }
}
