//! OpenCode sessions, from the `session_v2` table of OpenCode's database, or
//! `session` before OpenCode 2. Sub-agents' sessions are left out, and so are
//! archived ones, which `opencode run --archived` makes for scripts.

use std::{collections::HashMap, path::Path};

use rusqlite::{Connection, OptionalExtension, Statement};
use serde::Deserialize;

use super::{Folders, Session, Stamp, Tool, clean_title, sqlite, typed_text, windows_path};

/// The most sessions read, newest first.
const ROW_LIMIT: u32 = 10_000;

/// What was read, kept until the database or its log changes.
#[derive(Default)]
pub(super) struct Cache {
    stamps: Option<[Option<Stamp>; 2]>,
    sessions: Vec<Session>,
    /// The first prompt of each session OpenCode has not titled, which never
    /// changes once typed.
    prompts: HashMap<String, String>,
}

impl Cache {
    /// Adds the sessions in the database `db`.
    pub(super) fn scan(
        &mut self,
        db: &Path,
        reads: &mut usize,
        folders: &mut Folders,
        sessions: &mut Vec<Session>,
    ) {
        let stamps = [Stamp::at(db), Stamp::at(&sqlite::wal(db))];
        if stamps[0].is_none() {
            *self = Cache::default();
            return;
        }
        if self.stamps != Some(stamps) {
            *reads += 1;
            // A database that cannot be read now is tried again next time.
            let found = self.read(db, folders);
            self.stamps = found.is_some().then_some(stamps);
            self.sessions = found.unwrap_or_default();
        }
        sessions.extend(self.sessions.iter().cloned());
    }

    fn read(&mut self, db: &Path, folders: &mut Folders) -> Option<Vec<Session>> {
        let connection = sqlite::open(db)?;
        let table = ["session_v2", "session"]
            .into_iter()
            .find(|table| sqlite::has_table(&connection, table))?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT id, directory, title, time_updated FROM {table} \
                 WHERE parent_id IS NULL AND time_archived IS NULL \
                 ORDER BY time_updated DESC LIMIT {ROW_LIMIT}"
            ))
            .ok()?;
        let mut rows = statement.query([]).ok()?;
        let mut found = Vec::new();
        while let Some(row) = rows.next().ok()? {
            let Some(id) = sqlite::text(row, 0).filter(|id| Tool::OpenCode.accepts(id)) else {
                continue;
            };
            let Some(cwd) = sqlite::text(row, 1).as_deref().and_then(windows_path) else {
                continue;
            };
            let title = sqlite::text(row, 2)
                .filter(|title| !default_title(title))
                .as_deref()
                .and_then(clean_title);
            let updated = sqlite::integer(row, 3).unwrap_or(0).max(0) as u64;
            found.push((id, cwd, title, updated));
        }
        drop(rows);
        drop(statement);

        // A session OpenCode has not titled goes by its first prompt.
        let mut first = (table == "session_v2")
            .then(|| first_prompt_statement(&connection))
            .flatten();
        let mut sessions = Vec::new();
        for (id, cwd, title, updated) in found {
            let title = match title {
                Some(title) => Some(title),
                None if !folders.exists(&cwd) => None,
                None => self.prompt(&id, first.as_mut()),
            };
            if let Some(title) = title {
                sessions.push(Session {
                    tool: Tool::OpenCode,
                    id,
                    title,
                    cwd,
                    updated,
                });
            }
        }
        Some(sessions)
    }

    fn prompt(&mut self, id: &str, statement: Option<&mut Statement>) -> Option<String> {
        if let Some(prompt) = self.prompts.get(id) {
            return Some(prompt.clone());
        }
        let data: String = statement?
            .query_row([id], |row| Ok(sqlite::text(row, 0)))
            .optional()
            .ok()?
            .flatten()?;
        #[derive(Deserialize)]
        struct Message {
            text: Option<String>,
        }
        let prompt = serde_json::from_str::<Message>(&data)
            .ok()?
            .text
            .as_deref()
            .and_then(typed_text)?;
        self.prompts.insert(id.into(), prompt.clone());
        Some(prompt)
    }
}

fn first_prompt_statement(connection: &Connection) -> Option<Statement<'_>> {
    connection
        .prepare(
            "SELECT data FROM session_message WHERE session_id = ?1 AND type = 'user' \
             ORDER BY seq LIMIT 1",
        )
        .ok()
}

/// The title OpenCode gives a session until it names it.
fn default_title(title: &str) -> bool {
    title.starts_with("New session - ") || title.starts_with("Child session - ")
}
