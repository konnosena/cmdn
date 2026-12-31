use super::*;
use serde_json::json;
use std::{ffi::OsString, fs, io::Write};

const ID_A: &str = "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0";
const ID_B: &str = "11111111-2222-4333-8444-555555555555";
const ID_C: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const ID_D: &str = "019cd6b2-56fb-72f0-99a3-47513d0e999a";
const ID_E: &str = "019e261e-f50e-7430-9ea6-85d307329750";
const ID_F: &str = "019e26a2-90bc-7412-9717-854fdb9a0001";

/// An OpenCode session: id, parent, directory, title, updated, archived.
type OpenCodeRow<'a> = (&'a str, Option<&'a str>, &'a str, &'a str, i64, Option<i64>);

struct Fixture {
    root: tempfile::TempDir,
    work: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work folder");
        fs::create_dir_all(&work).unwrap();
        Fixture { root, work }
    }

    fn roots(&self) -> Roots {
        Roots {
            claude: Some(self.root.path().join("claude").join("projects")),
            codex: Some(self.root.path().join("codex")),
            agy: Some(self.agy_root()),
            opencode: Some(self.opencode_db()),
        }
    }

    fn cwd(&self) -> String {
        self.work.to_string_lossy().into_owned()
    }

    fn claude(&self, id: &str, lines: &[Value]) -> PathBuf {
        let project = self
            .root
            .path()
            .join("claude")
            .join("projects")
            .join("M--work");
        fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{id}.jsonl"));
        fs::write(&path, jsonl(lines)).unwrap();
        path
    }

    fn codex_rollout(&self, id: &str, lines: &[Value], compressed: bool) -> PathBuf {
        let day = self
            .root
            .path()
            .join("codex")
            .join("sessions")
            .join("2026")
            .join("12")
            .join("28");
        fs::create_dir_all(&day).unwrap();
        let name = format!("rollout-2026-12-28T10-00-00-{id}.jsonl");
        let text = jsonl(lines);
        if compressed {
            let path = day.join(format!("{name}.zst"));
            let bytes = zstd::encode_all(text.as_bytes(), 0).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        } else {
            let path = day.join(name);
            fs::write(&path, text).unwrap();
            path
        }
    }

    fn codex_index(&self, lines: &[Value]) {
        let home = self.root.path().join("codex");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("session_index.jsonl"), jsonl(lines)).unwrap();
    }

    fn agy_root(&self) -> PathBuf {
        self.root
            .path()
            .join("home")
            .join(".gemini")
            .join("antigravity-cli")
    }

    fn agy_history(&self, lines: &[Value]) {
        fs::create_dir_all(self.agy_root()).unwrap();
        fs::write(self.agy_root().join("history.jsonl"), jsonl(lines)).unwrap();
    }

    /// agy's summaries, one row per `(id, title, preview, workspace URIs,
    /// last modified, parent)`.
    fn agy_summaries(&self, rows: &[(&str, &str, &str, &str, &str, &str)]) -> PathBuf {
        fs::create_dir_all(self.agy_root()).unwrap();
        let path = self.agy_root().join("conversation_summaries.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(AGY_SCHEMA).unwrap();
        for row in rows {
            db.execute(
                "INSERT INTO conversation_summaries (conversation_id, title, preview, \
                 workspace_uris, last_modified_time, parent_conversation_id, last_user_input_time) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5)",
                [row.0, row.1, row.2, row.3, row.4, row.5],
            )
            .unwrap();
        }
        path
    }

    fn agy_conversation(&self, id: &str) {
        let folder = self.agy_root().join("conversations");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(format!("{id}.db")), b"SQLite format 3\0").unwrap();
    }

    fn opencode_db(&self) -> PathBuf {
        self.root
            .path()
            .join("share")
            .join("opencode")
            .join("opencode.db")
    }

    /// OpenCode's database, one session per `(id, parent, directory, title,
    /// updated, archived)` and one message per `(session, seq, type, data)`.
    fn opencode(&self, sessions: &[OpenCodeRow], messages: &[(&str, i64, &str, Value)]) -> PathBuf {
        let path = self.opencode_db();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(OPENCODE_SCHEMA).unwrap();
        for session in sessions {
            db.execute(
                "INSERT INTO session_v2 (id, project_id, parent_id, slug, directory, title, \
                 version, time_created, time_updated, time_archived) \
                 VALUES (?1, 'global', ?2, 'slug', ?3, ?4, '2.7.0', ?5, ?5, ?6)",
                rusqlite::params![
                    session.0, session.1, session.2, session.3, session.4, session.5
                ],
            )
            .unwrap();
        }
        for (index, message) in messages.iter().enumerate() {
            db.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, \
                 time_updated, data) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5)",
                rusqlite::params![
                    format!("msg_{index}"),
                    message.0,
                    message.2,
                    message.1,
                    message.3.to_string()
                ],
            )
            .unwrap();
        }
        path
    }
}

/// The table agy 1.6 keeps its summaries in.
const AGY_SCHEMA: &str = r#"
CREATE TABLE `conversation_summaries` (`conversation_id` text,`title` text NOT NULL DEFAULT "",
`preview` text NOT NULL DEFAULT "",`step_count` integer NOT NULL DEFAULT 0,
`last_modified_time` datetime NOT NULL,`workspace_uris` text NOT NULL,`status` text NOT NULL DEFAULT "",
`source` text NOT NULL DEFAULT "",`project_id` text NOT NULL DEFAULT "",`agent_name` text NOT NULL DEFAULT "",
`parent_conversation_id` text NOT NULL DEFAULT "",`nesting_depth` integer NOT NULL DEFAULT 0,
`battle_id` text NOT NULL DEFAULT "",`winning_conversation_id` text NOT NULL DEFAULT "",
`not_fully_idle` numeric NOT NULL DEFAULT false,`killed` numeric NOT NULL DEFAULT false,
`last_user_input_time` datetime NOT NULL,`last_user_input_step_index` integer NOT NULL DEFAULT -1,
`app_data_dir` text NOT NULL DEFAULT "",`raw_summary` blob, group_id TEXT NOT NULL DEFAULT '',
PRIMARY KEY (`conversation_id`));
"#;

/// The tables of OpenCode 2.7 that the session list reads.
const OPENCODE_SCHEMA: &str = r#"
CREATE TABLE `session_v2` (`id` text PRIMARY KEY, `project_id` text NOT NULL, `workspace_id` text,
`parent_id` text, `fork_session_id` text, `fork_boundary` text, `slug` text NOT NULL,
`directory` text NOT NULL, `path` text, `title` text, `version` text NOT NULL, `share_url` text,
`summary_additions` integer, `summary_deletions` integer, `summary_files` integer,
`summary_diffs` text, `metadata` text, `cost` real DEFAULT 0 NOT NULL,
`tokens_input` integer DEFAULT 0 NOT NULL, `tokens_output` integer DEFAULT 0 NOT NULL,
`tokens_reasoning` integer DEFAULT 0 NOT NULL, `tokens_cache_read` integer DEFAULT 0 NOT NULL,
`tokens_cache_write` integer DEFAULT 0 NOT NULL, `revert` text, `permission` text, `agent` text,
`model` text, `time_created` integer NOT NULL, `time_updated` integer NOT NULL,
`time_compacting` integer, `time_archived` integer, `time_suspended` integer,
`resume_attempts` integer DEFAULT 0 NOT NULL, `time_idle` integer, `time_viewed` integer,
`idle_outcome` text, `time_busy` integer, `doorbell` integer DEFAULT false NOT NULL);
CREATE INDEX `session_v2_parent_time_updated_idx` ON `session_v2` (`parent_id`,`time_updated`);
CREATE TABLE "session_message" (`id` text PRIMARY KEY, `session_id` text NOT NULL,
`type` text NOT NULL, `seq` integer NOT NULL, `time_created` integer NOT NULL,
`time_updated` integer NOT NULL, `data` text NOT NULL);
CREATE UNIQUE INDEX `session_message_session_seq_idx` ON `session_message` (`session_id`,`seq`);
CREATE INDEX `session_message_session_type_seq_idx` ON `session_message` (`session_id`,`type`,`seq`);
"#;

const SES_A: &str = "ses_17f0a1b2c3d4AbCdEfGhIjKlMn";
const SES_B: &str = "ses_17f0a1b2c3d5ZyXwVuTsRqPoNm";
const SES_C: &str = "ses_17f0a1b2c3d6aaaaaaaaaaaaaa";
const SES_D: &str = "ses_17f0a1b2c3d7BBBBBBBBBBBBBB";
const SES_E: &str = "ses_17f0a1b2c3d8cccccccccccccc";
const SES_F: &str = "ses_17f0a1b2c3d9DDDDDDDDDDDDDD";
const SES_G: &str = "ses_17f0a1b2c3daeeeeeeeeeeeeee";

/// A folder as agy writes it in a summary.
fn file_uri(path: &str) -> String {
    format!("file:///{}", path.replace('\\', "/").replace(' ', "%20"))
}

fn agy_prompt(id: Option<&str>, display: &str, workspace: &str, time: u64) -> Value {
    let mut line = json!({ "display": display, "timestamp": time, "workspace": workspace });
    if let Some(id) = id {
        line["conversationId"] = json!(id);
    }
    line
}

fn agy_command(id: &str, display: &str, workspace: &str, time: u64) -> Value {
    let mut line = agy_prompt(Some(id), display, workspace, time);
    line["type"] = json!("slash_command");
    line
}

fn tools(sessions: &[Session]) -> Vec<Tool> {
    let mut tools: Vec<Tool> = sessions.iter().map(|session| session.tool).collect();
    tools.sort_by_key(|tool| tool.program());
    tools.dedup();
    tools
}

fn jsonl(lines: &[Value]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn user(cwd: &str, content: Value) -> Value {
    json!({
        "type": "user", "isSidechain": false, "entrypoint": "cli", "cwd": cwd,
        "sessionId": ID_A, "timestamp": "2026-12-28T10:00:00Z",
        "message": { "role": "user", "content": content },
    })
}

fn assistant(cwd: &str, text: &str) -> Value {
    json!({
        "type": "assistant", "isSidechain": false, "cwd": cwd,
        "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] },
    })
}

fn codex_meta(id: &str, cwd: &str, source: Value) -> Value {
    json!({
        "timestamp": "2026-12-28T10:00:00Z", "type": "session_meta",
        "payload": {
            "id": id, "cwd": cwd, "originator": "codex-tui", "source": source,
            "thread_source": "user", "base_instructions": { "text": "x".repeat(4000) },
        },
    })
}

fn codex_user(text: &str) -> Value {
    json!({
        "type": "response_item",
        "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": text }] },
    })
}

fn titles(sessions: &[Session]) -> Vec<(&str, &str)> {
    sessions
        .iter()
        .map(|session| (session.id.as_str(), session.title.as_str()))
        .collect()
}

fn append(path: &Path, lines: &[Value]) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(jsonl(lines).as_bytes()).unwrap();
}

#[test]
fn claude_titles_prefer_custom_then_ai_then_summary_then_the_first_prompt() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let opening = [
        json!({ "type": "summary", "summary": "Old summary", "leafUuid": "x" }),
        json!({ "type": "permission-mode", "permissionMode": "default", "sessionId": ID_A }),
        user(
            &cwd,
            json!("<local-command-caveat>Caveat</local-command-caveat>"),
        )
        .as_object()
        .map(|line| {
            let mut line = line.clone();
            line.insert("isMeta".into(), json!(true));
            Value::Object(line)
        })
        .unwrap(),
        user(
            &cwd,
            json!("<command-name>/model</command-name>\n<command-message>model</command-message>"),
        ),
        user(
            &cwd,
            json!([
                { "type": "text", "text": "<system-reminder>Remember this</system-reminder>" },
                { "type": "text", "text": "  Fix the\nlogin   page  " },
            ]),
        ),
        assistant(&cwd, "Done"),
    ];
    fixture.claude(
        ID_A,
        &[
            opening.as_slice(),
            &[
                json!({ "type": "ai-title", "aiTitle": "First AI title", "sessionId": ID_A }),
                json!({ "type": "custom-title", "customTitle": "My title", "sessionId": ID_A }),
                json!({ "type": "ai-title", "aiTitle": "Later AI title", "sessionId": ID_A }),
            ],
        ]
        .concat(),
    );
    fixture.claude(
        ID_B,
        &[
            opening.as_slice(),
            &[
                json!({ "type": "ai-title", "aiTitle": "First AI title", "sessionId": ID_B }),
                json!({ "type": "ai-title", "aiTitle": "Later AI title", "sessionId": ID_B }),
            ],
        ]
        .concat(),
    );
    fixture.claude(ID_C, &opening[..]);
    fixture.claude(ID_D, &opening[1..]);

    let mut scanner = Scanner::default();
    let sessions = scanner.scan(&fixture.roots());
    let mut found = titles(&sessions);
    found.sort();
    let mut expected = vec![
        (ID_A, "My title"),
        (ID_B, "Later AI title"),
        (ID_C, "Old summary"),
        (ID_D, "Fix the login page"),
    ];
    expected.sort();
    assert_eq!(found, expected);
    assert!(
        sessions
            .iter()
            .all(|session| session.tool == Tool::Claude && session.cwd == cwd)
    );
}

#[test]
fn claude_skips_side_threads_scripted_runs_prompts_never_typed_and_nested_files() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    // Only a sub-agent's thread and a tool result: nothing the user typed.
    let mut side = user(&cwd, json!("Search the code"));
    side["isSidechain"] = json!(true);
    let result = user(
        &cwd,
        json!([{ "type": "tool_result", "tool_use_id": "t", "content": "ok" }]),
    );
    fixture.claude(ID_A, &[side.clone(), result.clone(), assistant(&cwd, "Hi")]);
    // `claude -p`.
    let mut scripted = user(&cwd, json!("Summarize"));
    scripted["entrypoint"] = json!("sdk-cli");
    fixture.claude(ID_B, &[scripted]);
    // A compacted session's summary is not a prompt.
    let mut compact = user(&cwd, json!("This session is being continued"));
    compact["isCompactSummary"] = json!(true);
    fixture.claude(ID_C, &[compact, user(&cwd, json!("Real question"))]);
    // Transcripts in folders inside the project are not sessions.
    let nested = fixture
        .root
        .path()
        .join("claude")
        .join("projects")
        .join("M--work")
        .join(ID_C)
        .join("subagents");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join(format!("{ID_D}.jsonl")),
        jsonl(&[user(&cwd, json!("Nested"))]),
    )
    .unwrap();
    // Not a session id.
    let project = fixture
        .root
        .path()
        .join("claude")
        .join("projects")
        .join("M--work");
    fs::write(
        project.join("agent-1234.jsonl"),
        jsonl(&[user(&cwd, json!("Agent"))]),
    )
    .unwrap();

    let sessions = Scanner::default().scan(&fixture.roots());
    assert_eq!(titles(&sessions), [(ID_C, "Real question")]);
}

#[test]
fn claude_reads_titles_from_the_tail_of_a_long_transcript() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let filler = assistant(&cwd, &"y".repeat(1000));
    let mut lines = vec![
        user(&cwd, json!("Start")),
        json!({ "type": "custom-title", "customTitle": "Stale title", "sessionId": ID_A }),
    ];
    lines.extend(std::iter::repeat_n(filler, 300));
    lines
        .push(json!({ "type": "custom-title", "customTitle": "Current title", "sessionId": ID_A }));
    lines.push(assistant(&cwd, "Bye"));
    let path = fixture.claude(ID_A, &lines);
    assert!(fs::metadata(&path).unwrap().len() > TAIL_SIZE * 2);

    let sessions = Scanner::default().scan(&fixture.roots());
    assert_eq!(titles(&sessions), [(ID_A, "Current title")]);
}

#[test]
fn codex_names_come_from_the_index_and_folders_from_the_rollout() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    fixture.codex_index(&[
        json!({ "id": ID_D, "thread_name": "Old name", "updated_at": "2026-12-27T00:00:00Z" }),
        json!({ "id": ID_E, "thread_name": "Exec name", "updated_at": "2026-12-27T00:00:00Z" }),
        json!({ "id": ID_D, "thread_name": "New name", "updated_at": "2026-12-28T00:00:00Z" }),
    ]);
    fixture.codex_rollout(
        ID_D,
        &[
            codex_meta(ID_D, &cwd, json!("vscode")),
            codex_user("<environment_context>\n  <cwd>x</cwd>\n</environment_context>"),
            codex_user("Ignored once named"),
        ],
        false,
    );
    // A compressed older session without a name: its first typed message.
    fixture.codex_rollout(
        ID_F,
        &[
            codex_meta(ID_F, &cwd, json!("cli")),
            codex_user("# AGENTS.md instructions for M:\\work\n\nBe brief."),
            codex_user("<permissions instructions>\nAsk first\n</permissions instructions>"),
            codex_user("Add a  settings\npage"),
        ],
        true,
    );
    // `codex exec` and a sub-agent are left out.
    fixture.codex_rollout(
        ID_E,
        &[codex_meta(ID_E, &cwd, json!("exec")), codex_user("Run")],
        false,
    );
    fixture.codex_rollout(
        ID_A,
        &[
            codex_meta(ID_A, &cwd, json!({ "subagent": { "other": "guardian" } })),
            codex_user("Review"),
        ],
        true,
    );
    // Archived sessions are left out.
    let archived = fixture.root.path().join("codex").join("archived_sessions");
    fs::create_dir_all(&archived).unwrap();
    fs::write(
        archived.join(format!("rollout-2026-12-01T10-00-00-{ID_B}.jsonl")),
        jsonl(&[codex_meta(ID_B, &cwd, json!("cli")), codex_user("Archived")]),
    )
    .unwrap();

    let sessions = Scanner::default().scan(&fixture.roots());
    let mut found = titles(&sessions);
    found.sort();
    assert_eq!(found, [(ID_D, "New name"), (ID_F, "Add a settings page")]);
    assert!(
        sessions
            .iter()
            .all(|session| session.tool == Tool::Codex && session.cwd == cwd)
    );
}

#[test]
fn sessions_in_folders_that_no_longer_exist_are_hidden() {
    let fixture = Fixture::new();
    let gone = fixture
        .root
        .path()
        .join("deleted")
        .to_string_lossy()
        .into_owned();
    let cwd = fixture.cwd();
    fixture.claude(ID_A, &[user(&gone, json!("Gone"))]);
    fixture.claude(ID_B, &[user(&cwd, json!("Here"))]);
    fixture.claude(ID_C, &[user("/home/me/project", json!("Linux"))]);
    fixture.codex_rollout(
        ID_D,
        &[
            codex_meta(ID_D, &gone, json!("cli")),
            codex_user("Gone too"),
        ],
        false,
    );

    let sessions = Scanner::default().scan(&fixture.roots());
    assert_eq!(titles(&sessions), [(ID_B, "Here")]);
}

#[test]
fn sessions_are_listed_newest_first() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let old = fixture.claude(ID_A, &[user(&cwd, json!("Older"))]);
    let new = fixture.codex_rollout(
        ID_D,
        &[codex_meta(ID_D, &cwd, json!("cli")), codex_user("Newer")],
        false,
    );
    let now = SystemTime::now();
    File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(now - std::time::Duration::from_secs(3600))
        .unwrap();
    File::options()
        .write(true)
        .open(&new)
        .unwrap()
        .set_modified(now)
        .unwrap();

    let sessions = Scanner::default().scan(&fixture.roots());
    assert_eq!(titles(&sessions), [(ID_D, "Newer"), (ID_A, "Older")]);
    assert!(sessions[0].updated > sessions[1].updated);
}

#[test]
fn a_second_scan_reuses_what_it_read_and_reads_only_what_was_appended() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let path = fixture.claude(ID_A, &[user(&cwd, json!("Start"))]);
    fixture.claude(ID_B, &[user(&cwd, json!("Other"))]);
    fixture.codex_rollout(
        ID_D,
        &[codex_meta(ID_D, &cwd, json!("cli")), codex_user("Codex")],
        true,
    );
    fixture.codex_index(&[
        json!({ "id": ID_D, "thread_name": "Named", "updated_at": "2026-12-28T00:00:00Z" }),
    ]);

    let mut scanner = Scanner::default();
    let first = scanner.scan(&fixture.roots());
    assert_eq!(scanner.reads, 3);
    assert_eq!(first.len(), 3);

    let second = scanner.scan(&fixture.roots());
    assert_eq!(scanner.reads, 3, "nothing changed, so nothing is read");
    assert_eq!(first, second);

    // A partly written line is left for the next scan.
    append(
        &path,
        &[json!({ "type": "ai-title", "aiTitle": "Named later", "sessionId": ID_A })],
    );
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(br#"{"type":"custom-title","customTi"#)
        .unwrap();
    drop(file);
    let third = scanner.scan(&fixture.roots());
    assert_eq!(scanner.reads, 4);
    assert!(titles(&third).contains(&(ID_A, "Named later")));

    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(format!("tle\":\"Custom\",\"sessionId\":\"{ID_A}\"}}\n").as_bytes())
        .unwrap();
    drop(file);
    let fourth = scanner.scan(&fixture.roots());
    assert_eq!(scanner.reads, 5);
    assert!(titles(&fourth).contains(&(ID_A, "Custom")));

    // A renamed Codex thread needs only the index again.
    fixture.codex_index(&[
        json!({ "id": ID_D, "thread_name": "Named", "updated_at": "2026-12-28T00:00:00Z" }),
        json!({ "id": ID_D, "thread_name": "Renamed", "updated_at": "2026-12-29T00:00:00Z" }),
    ]);
    let fifth = scanner.scan(&fixture.roots());
    assert_eq!(scanner.reads, 5);
    assert!(titles(&fifth).contains(&(ID_D, "Renamed")));

    // A deleted transcript leaves the list and the cache.
    fs::remove_file(&path).unwrap();
    let sixth = scanner.scan(&fixture.roots());
    assert!(!titles(&sixth).iter().any(|(id, _)| *id == ID_A));
    assert_eq!(scanner.claude.len(), 1);
}

#[test]
fn a_new_session_is_listed_once_its_first_prompt_arrives() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let path = fixture.claude(
        ID_A,
        &[json!({ "type": "permission-mode", "permissionMode": "default" })],
    );
    let mut scanner = Scanner::default();
    assert!(scanner.scan(&fixture.roots()).is_empty());
    append(&path, &[user(&cwd, json!("Hello"))]);
    assert_eq!(titles(&scanner.scan(&fixture.roots())), [(ID_A, "Hello")]);
}

#[test]
fn each_tool_accepts_only_its_own_session_ids() {
    for id in [ID_A, ID_D, "ABCDEF01-2345-6789-abcd-ef0123456789"] {
        assert!(is_uuid(id), "{id}");
    }
    for id in [
        "",
        "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f",
        "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f00",
        "0f1e2d3c4b5a-4968-8776-a5b4c3d2e1f0-",
        "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1fg",
        "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f&",
        "0f1e2d3c-4b5a-4968-8776 a5b4c3d2e1f0",
        "../../../../../../windows/system32",
        "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0 & calc",
        "０f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f",
    ] {
        assert!(!is_uuid(id), "{id}");
    }

    let resume = Resume::new(Tool::Claude, "ABCDEF01-2345-6789-abcd-ef0123456789").unwrap();
    assert_eq!(
        resume.args(),
        ["claude", "--resume", "abcdef01-2345-6789-abcd-ef0123456789"]
    );
    assert_eq!(
        Resume::new(Tool::Codex, ID_D).unwrap().args(),
        ["codex", "resume", ID_D]
    );
    assert!(Resume::new(Tool::Codex, "x & calc").is_none());

    let parsed: Resume = serde_json::from_value(json!({ "tool": "codex", "id": ID_D })).unwrap();
    assert_eq!(parsed, Resume::new(Tool::Codex, ID_D).unwrap());
    assert!(
        serde_json::from_value::<Resume>(json!({ "tool": "codex", "id": "1 & calc" })).is_err()
    );
    assert!(serde_json::from_value::<Resume>(json!({ "tool": "cmd", "id": ID_D })).is_err());

    // agy takes the same UUIDs.
    assert_eq!(
        Resume::new(Tool::Agy, &ID_A.to_ascii_uppercase())
            .unwrap()
            .args(),
        ["agy", "--conversation", ID_A]
    );
    assert!(Resume::new(Tool::Agy, SES_A).is_none());

    // OpenCode's ids are `ses_` and 26 letters and digits, case kept.
    for id in [SES_A, SES_B, SES_C, SES_D] {
        assert!(Tool::OpenCode.accepts(id), "{id}");
        assert!(!Tool::Claude.accepts(id) && !Tool::Codex.accepts(id) && !Tool::Agy.accepts(id));
    }
    for id in [
        "",
        "ses_",
        ID_A,
        "ses_17f0a1b2c3d4AbCdEfGhIjKlM",
        "ses_17f0a1b2c3d4AbCdEfGhIjKlMnO",
        "SES_17f0a1b2c3d4AbCdEfGhIjKlMn",
        "ses-17f0a1b2c3d4AbCdEfGhIjKlMn",
        "ses_17f0a1b2c3d4AbCdEfGhIj&calc",
        "ses_17f0a1b2c3d4AbCdEfGhIj calc",
        "ses_17f0a1b2c3d4AbCdEfGhI\"&x\"",
        "ses_17f0a1b2c3d4AbCdEfGh%PATH%",
        "ses_17f0a1b2c3d4AbCdEfGhIj^|x",
        "ses_17f0a1b2c3d4AbCdEfGhIj\nx",
        "ses_17f0a1b2c3d4AbCdEfGhIj\\..",
        "ses_17f0a1b2c3d4AbCdEfGhIjKlＭ",
        "ses_17f0a1b2c3d4AbCdEfGhIjKlMn & calc",
    ] {
        assert!(!Tool::OpenCode.accepts(id), "{id}");
        assert!(Resume::new(Tool::OpenCode, id).is_none(), "{id}");
    }
    assert_eq!(
        Resume::new(Tool::OpenCode, SES_A).unwrap().args(),
        ["opencode", "--session", SES_A]
    );
    let parsed: Resume =
        serde_json::from_value(json!({ "tool": "opencode", "id": SES_B })).unwrap();
    assert_eq!(parsed, Resume::new(Tool::OpenCode, SES_B).unwrap());
    for (tool, id) in [
        ("opencode", ID_A),
        ("opencode", "ses_17f0a1b2c3d4AbCdEfGhIj&calc"),
        ("agy", SES_A),
        ("agy", "1 & calc"),
        ("claude", SES_A),
        ("OpenCode", SES_A),
    ] {
        assert!(
            serde_json::from_value::<Resume>(json!({ "tool": tool, "id": id })).is_err(),
            "{tool} {id}"
        );
    }
    assert_eq!(
        serde_json::to_value(Tool::OpenCode).unwrap(),
        json!("opencode")
    );
    assert_eq!(serde_json::to_value(Tool::Agy).unwrap(), json!("agy"));
}

#[test]
fn tools_are_found_the_way_cmd_finds_them() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    fs::write(first.path().join("codex"), "#!/bin/sh").unwrap();
    fs::write(second.path().join("codex.cmd"), "@echo off").unwrap();
    fs::create_dir(first.path().join("claude.exe")).unwrap();
    let path = env::join_paths([Path::new("relative"), first.path(), second.path()]).unwrap();

    assert_eq!(
        find_program(&path, ".com;.exe;.bat;.cmd", "codex"),
        Some(second.path().join("codex.cmd")),
        "a file without an extension is not a program, so the .cmd in the next folder runs"
    );
    assert_eq!(find_program(&path, ".COM;.EXE;.BAT;.CMD", "claude"), None);
    assert_eq!(find_program(&path, ".EXE", "codex"), None);
}

#[test]
fn agy_lists_the_conversations_typed_into_with_their_titles_folders_and_times() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let uri = json!([file_uri(&cwd)]).to_string();
    let other = fixture.root.path().join("other folder");
    fs::create_dir_all(&other).unwrap();
    let other = other.to_string_lossy().into_owned();
    fixture.agy_history(&[
        // The first line of a new conversation may come before its id.
        agy_prompt(None, "Before the id", &cwd, 1),
        agy_command(ID_A, "/model", &cwd, 1_798_448_000_000),
        agy_prompt(Some(ID_A), "Typed in A", &cwd, 1_798_448_100_000),
        agy_prompt(Some(ID_B), "Typed in B", &cwd, 1_798_448_100_000),
        agy_prompt(
            Some(&ID_C.to_ascii_uppercase()),
            "  First\nprompt of C ",
            &other,
            1_798_448_200_000,
        ),
        agy_prompt(Some(ID_C), "Second prompt of C", &cwd, 1_798_452_000_000),
        agy_command(ID_E, "/resume", &cwd, 1_798_448_000_000),
        agy_prompt(Some(ID_F), "Asked a sub-agent", &cwd, 1_798_448_000_000),
        agy_prompt(Some(ID_D), "Deleted later", &cwd, 1_798_448_000_000),
        json!("not an object"),
        json!({ "conversationId": "x & calc", "display": "Bad id", "workspace": cwd }),
    ]);
    fixture.agy_summaries(&[
        (
            ID_A,
            "Generated title",
            "Ignored preview",
            &uri,
            "2026-12-15 03:48:16.1081856+00:00",
            "",
        ),
        (
            ID_B,
            "",
            "Preview of B",
            &uri,
            "2026-12-15 12:48:16+09:00",
            "",
        ),
        // `agy -p`: never in the history.
        (
            "22222222-3333-4444-8555-666666666666",
            "Headless",
            "Run by a script",
            &uri,
            "2026-12-15 03:48:16+00:00",
            "",
        ),
        // Only a slash command, and nothing agy could name it by.
        (ID_E, "", "", &uri, "0001-01-01 00:00:00+00:00", ""),
        (
            ID_F,
            "Sub-agent",
            "",
            &uri,
            "2026-12-15 03:48:16+00:00",
            ID_A,
        ),
        (ID_D, "Deleted", "", &uri, "2026-12-15 03:48:16+00:00", ""),
    ]);
    for id in [
        ID_A,
        ID_B,
        ID_C,
        ID_E,
        ID_F,
        "22222222-3333-4444-8555-666666666666",
    ] {
        fixture.agy_conversation(id);
    }

    let sessions = Scanner::default().scan(&fixture.roots());
    let found: Vec<_> = sessions
        .iter()
        .map(|session| {
            (
                session.tool,
                session.id.as_str(),
                session.title.as_str(),
                session.cwd.as_str(),
                session.updated,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            // No summary yet: the history gives all of it.
            (
                Tool::Agy,
                ID_C,
                "First prompt of C",
                other.as_str(),
                1_798_452_000_000
            ),
            (
                Tool::Agy,
                ID_A,
                "Generated title",
                cwd.as_str(),
                1_798_448_100_000
            ),
            (
                Tool::Agy,
                ID_B,
                "Preview of B",
                cwd.as_str(),
                1_798_448_100_000
            ),
        ]
    );
}

#[test]
fn agy_uses_the_summary_time_when_it_is_later_and_reads_again_only_after_a_change() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let uri = json!([file_uri(&cwd)]).to_string();
    fixture.agy_history(&[agy_prompt(Some(ID_A), "Hello", &cwd, 1_700_000_000_000)]);
    let db = fixture.agy_summaries(&[(
        ID_A,
        "Title",
        "",
        &uri,
        "2026-12-15 03:48:16.1081856+00:00",
        "",
    )]);
    fixture.agy_conversation(ID_A);

    let mut scanner = Scanner::default();
    let first = scanner.scan(&fixture.roots());
    assert_eq!(first[0].updated, 1_797_306_496_108);
    let reads = scanner.reads;
    assert_eq!(scanner.scan(&fixture.roots()), first);
    assert_eq!(scanner.reads, reads, "nothing changed, so nothing is read");

    let writer = rusqlite::Connection::open(&db).unwrap();
    writer
        .execute("UPDATE conversation_summaries SET title = 'Renamed'", [])
        .unwrap();
    drop(writer);
    let renamed = scanner.scan(&fixture.roots());
    assert_eq!(titles(&renamed), [(ID_A, "Renamed")]);
    assert_eq!(scanner.reads, reads + 1);

    // A conversation agy cleaned up leaves the list.
    fs::remove_file(
        fixture
            .agy_root()
            .join("conversations")
            .join(format!("{ID_A}.db")),
    )
    .unwrap();
    assert!(scanner.scan(&fixture.roots()).is_empty());
}

#[test]
fn opencode_lists_top_level_sessions_and_names_untitled_ones_by_their_first_prompt() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd().replace('\\', "/");
    let gone = fixture
        .root
        .path()
        .join("gone")
        .to_string_lossy()
        .replace('\\', "/");
    fixture.opencode(
        &[
            (
                SES_A,
                None,
                &cwd,
                "Fix the  login\npage",
                1_798_452_000_000,
                None,
            ),
            (
                SES_B,
                Some(SES_A),
                &cwd,
                "Sub-agent task",
                1_798_452_100_000,
                None,
            ),
            (
                SES_C,
                None,
                &cwd,
                "Archived run",
                1_798_452_200_000,
                Some(1_798_452_300_000),
            ),
            (SES_D, None, &cwd, "", 1_798_448_400_000, None),
            (
                SES_E,
                None,
                &cwd,
                "New session - 2026-12-28T09:00:00.000Z",
                1_798_448_300_000,
                None,
            ),
            (
                SES_F,
                None,
                &cwd,
                "New session - 2026-12-28T09:00:00.000Z",
                1_798_448_200_000,
                None,
            ),
            (
                SES_G,
                None,
                &gone,
                "Folder deleted",
                1_798_448_100_000,
                None,
            ),
            (
                "ses_17f0a1b2c3d4AbCdEf & calc",
                None,
                &cwd,
                "Bad id",
                1_798_448_000_000,
                None,
            ),
            (
                "ses_17f0a1b2c3dbLinuxPathxxxx",
                None,
                "/home/me/work",
                "Linux",
                1_798_448_000_000,
                None,
            ),
        ],
        &[
            (
                SES_D,
                0,
                "user",
                json!({ "time": { "created": 1 }, "text": "  Add a\nsettings page", "files": [] }),
            ),
            (SES_D, 1, "assistant", json!({ "text": "Done" })),
            (SES_D, 2, "user", json!({ "text": "Second prompt" })),
            (SES_E, 0, "idle", json!({})),
            (
                SES_E,
                1,
                "user",
                json!({ "text": "<system-reminder>x</system-reminder>Write tests" }),
            ),
        ],
    );

    let sessions = Scanner::default().scan(&fixture.roots());
    let found: Vec<_> = sessions
        .iter()
        .map(|session| {
            (
                session.tool,
                session.id.as_str(),
                session.title.as_str(),
                session.updated,
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                Tool::OpenCode,
                SES_A,
                "Fix the login page",
                1_798_452_000_000
            ),
            (
                Tool::OpenCode,
                SES_D,
                "Add a settings page",
                1_798_448_400_000
            ),
            (Tool::OpenCode, SES_E, "Write tests", 1_798_448_300_000),
        ]
    );
    assert!(sessions.iter().all(|session| session.cwd == fixture.cwd()));
}

#[test]
fn opencode_before_version_2_is_read_from_its_session_table() {
    let fixture = Fixture::new();
    let path = fixture.opencode_db();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE session (id text PRIMARY KEY, project_id text NOT NULL, parent_id text, \
         slug text NOT NULL, directory text NOT NULL, title text NOT NULL, version text NOT NULL, \
         time_created integer NOT NULL, time_updated integer NOT NULL, time_archived integer)",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session VALUES (?1, 'p', NULL, 's', ?2, 'Old title', '1.17.0', 1, 2, NULL)",
        [SES_A, &fixture.cwd()],
    )
    .unwrap();
    drop(db);
    assert_eq!(
        titles(&Scanner::default().scan(&fixture.roots())),
        [(SES_A, "Old title")]
    );
}

#[test]
fn opencode_reads_its_database_again_only_after_it_or_its_log_changes() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let db = fixture.opencode(&[(SES_A, None, &cwd, "First", 1, None)], &[]);
    let mut scanner = Scanner::default();
    assert_eq!(titles(&scanner.scan(&fixture.roots())), [(SES_A, "First")]);
    let reads = scanner.reads;
    scanner.scan(&fixture.roots());
    assert_eq!(scanner.reads, reads);

    // OpenCode writes through a log while it runs.
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.pragma_update(None, "journal_mode", "wal").unwrap();
    writer
        .execute("UPDATE session_v2 SET title = 'Second'", [])
        .unwrap();
    assert!(sqlite::wal(&db).exists());
    assert_eq!(titles(&scanner.scan(&fixture.roots())), [(SES_A, "Second")]);
    assert_eq!(scanner.reads, reads + 1);
    drop(writer);
}

#[test]
fn missing_unreadable_locked_and_unexpected_databases_give_no_sessions() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let uri = json!([file_uri(&cwd)]).to_string();

    // Nothing there at all.
    assert!(Scanner::default().scan(&fixture.roots()).is_empty());

    // The history without its database.
    fixture.agy_history(&[agy_prompt(Some(ID_A), "Hello", &cwd, 1)]);
    fixture.agy_conversation(ID_A);
    assert!(Scanner::default().scan(&fixture.roots()).is_empty());

    // Not a database.
    fs::write(
        fixture.agy_root().join("conversation_summaries.db"),
        b"not sqlite",
    )
    .unwrap();
    fs::create_dir_all(fixture.opencode_db().parent().unwrap()).unwrap();
    fs::write(fixture.opencode_db(), vec![0x5a; 8192]).unwrap();
    assert!(Scanner::default().scan(&fixture.roots()).is_empty());

    // Another version's tables.
    fs::remove_file(fixture.agy_root().join("conversation_summaries.db")).unwrap();
    let db =
        rusqlite::Connection::open(fixture.agy_root().join("conversation_summaries.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id text PRIMARY KEY, name text);
         INSERT INTO conversation_summaries VALUES ('0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0', 'x');",
    )
    .unwrap();
    drop(db);
    fs::remove_file(fixture.opencode_db()).unwrap();
    let db = rusqlite::Connection::open(fixture.opencode_db()).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id text PRIMARY KEY, directory text, title text, time_updated integer);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_v2 VALUES (?1, ?2, 'Title', 1)",
        [SES_A, &cwd],
    )
    .unwrap();
    drop(db);
    assert!(Scanner::default().scan(&fixture.roots()).is_empty());

    // A log without its index: SQLite would create the index file.
    fs::remove_file(fixture.agy_root().join("conversation_summaries.db")).unwrap();
    let summaries =
        fixture.agy_summaries(&[(ID_A, "Title", "", &uri, "2026-12-15 03:48:16+00:00", "")]);
    fs::write(sqlite::wal(&summaries), b"").unwrap();
    assert!(Scanner::default().scan(&fixture.roots()).is_empty());
    let shm = summaries.with_extension("db-shm");
    assert!(!shm.exists(), "the owner's files are left alone");
    fs::remove_file(sqlite::wal(&summaries)).unwrap();

    // Locked by its owner: the scan gives up quickly and tries again later.
    let mut scanner = Scanner::default();
    let owner = rusqlite::Connection::open(&summaries).unwrap();
    owner.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let started = std::time::Instant::now();
    assert!(scanner.scan(&fixture.roots()).is_empty());
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    owner.execute_batch("ROLLBACK").unwrap();
    drop(owner);
    assert_eq!(titles(&scanner.scan(&fixture.roots())), [(ID_A, "Title")]);
}

#[test]
fn tools_a_new_tab_cannot_run_are_left_out() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    fixture.claude(ID_A, &[user(&cwd, json!("Claude"))]);
    fixture.codex_rollout(
        ID_D,
        &[codex_meta(ID_D, &cwd, json!("cli")), codex_user("Codex")],
        false,
    );
    fixture.agy_history(&[agy_prompt(Some(ID_B), "agy", &cwd, 1)]);
    fixture.agy_summaries(&[(
        ID_B,
        "agy",
        "",
        &json!([file_uri(&cwd)]).to_string(),
        "2026-12-15 03:48:16+00:00",
        "",
    )]);
    fixture.agy_conversation(ID_B);
    fixture.opencode(&[(SES_A, None, &cwd, "OpenCode", 1, None)], &[]);
    let all = Scanner::default().scan(&fixture.roots());
    assert_eq!(
        tools(&all),
        [Tool::Agy, Tool::Claude, Tool::Codex, Tool::OpenCode]
    );

    // A PATH with only Claude Code and OpenCode, as npm installs them.
    let bin = tempfile::tempdir().unwrap();
    fs::write(bin.path().join("claude.exe"), b"MZ").unwrap();
    fs::write(bin.path().join("opencode"), "#!/bin/sh").unwrap();
    fs::write(bin.path().join("opencode.cmd"), "@echo off").unwrap();
    fs::write(bin.path().join("codex.ps1"), "").unwrap();
    let path = env::join_paths([bin.path()]).unwrap();
    let programs = Programs::from_vars(|name| match name {
        "PATH" => Some(path.clone()),
        _ => None,
    });
    let roots = fixture
        .roots()
        .installed(|tool| programs.find(tool.program()).is_some());
    assert!(roots.codex.is_none() && roots.agy.is_none());
    let sessions = Scanner::default().scan(&roots);
    assert_eq!(tools(&sessions), [Tool::Claude, Tool::OpenCode]);

    // No tool at all.
    let none = Scanner::default().scan(&fixture.roots().installed(|_| false));
    assert!(none.is_empty());
}

#[test]
fn each_tool_finds_its_data_where_its_variables_point() {
    let vars = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    };
    let roots = Roots::from_vars(vars(&[("USERPROFILE", r"C:\Users\me")]));
    assert_eq!(
        roots.claude.unwrap(),
        Path::new(r"C:\Users\me\.claude\projects")
    );
    assert_eq!(roots.codex.unwrap(), Path::new(r"C:\Users\me\.codex"));
    assert_eq!(
        roots.agy.unwrap(),
        Path::new(r"C:\Users\me\.gemini\antigravity-cli")
    );
    assert_eq!(
        roots.opencode.unwrap(),
        Path::new(r"C:\Users\me\.local\share\opencode\opencode.db")
    );

    let roots = Roots::from_vars(vars(&[
        ("USERPROFILE", r"C:\Users\me"),
        ("CLAUDE_CONFIG_DIR", r"D:\claude"),
        ("CODEX_HOME", r"D:\codex"),
        ("XDG_DATA_HOME", r"D:\data"),
        ("OPENCODE_DB", "other.db"),
    ]));
    assert_eq!(roots.claude.unwrap(), Path::new(r"D:\claude\projects"));
    assert_eq!(roots.codex.unwrap(), Path::new(r"D:\codex"));
    assert_eq!(
        roots.opencode.unwrap(),
        Path::new(r"D:\data\opencode\other.db")
    );

    let roots = Roots::from_vars(vars(&[
        ("XDG_DATA_HOME", r"D:\data"),
        ("OPENCODE_DB", r"E:\db\oc.db"),
    ]));
    assert_eq!(roots.opencode.unwrap(), Path::new(r"E:\db\oc.db"));
    assert!(roots.agy.is_none() && roots.claude.is_none());
    let roots = Roots::from_vars(vars(&[
        ("USERPROFILE", r"C:\Users\me"),
        ("OPENCODE_DB", ":memory:"),
    ]));
    assert!(roots.opencode.is_none());
}

#[test]
fn times_and_folders_in_agy_summaries_are_read() {
    use agy::{file_uri_path, parse_time};
    assert_eq!(
        parse_time("2026-12-15 03:48:16.1081856+00:00"),
        Some(1_797_306_496_108)
    );
    assert_eq!(
        parse_time("2026-12-15 12:48:16+09:00"),
        Some(1_797_306_496_000)
    );
    assert_eq!(
        parse_time("2026-12-15T03:48:16.108Z"),
        Some(1_797_306_496_108)
    );
    assert_eq!(parse_time("2000-02-29 00:00:00"), Some(951_782_400_000));
    for text in [
        "0001-01-01 00:00:00+00:00",
        "",
        "2026-13-01 00:00:00+00:00",
        "2026-12-15 03:48",
        "2026-12-15 03:48:16+0900",
        "+2026-12-15 03:48:16",
        "2026-12-15 03:48:16.+00:00",
    ] {
        assert_eq!(parse_time(text), None, "{text}");
    }

    assert_eq!(
        file_uri_path("file:///M:/Program/next-cmd").as_deref(),
        Some(r"M:\Program\next-cmd")
    );
    assert_eq!(
        file_uri_path("file:///c%3A/Users/me/%E4%BD%9C%E6%A5%AD%20folder").as_deref(),
        Some(r"c:\Users\me\作業 folder")
    );
    assert_eq!(
        file_uri_path("file://server/share/x").as_deref(),
        Some(r"\\server\share\x")
    );
    for uri in [
        "file:///home/me",
        "https://example.com/x",
        "file:///M:/bad%zz",
        "file:///M:/a%0Ab",
        "M:/x",
    ] {
        assert_eq!(file_uri_path(uri), None, "{uri}");
    }
}

#[test]
fn titles_are_one_line_and_bounded() {
    assert_eq!(
        clean_title(" a\n\tb \u{202e}c\u{0007}d ").as_deref(),
        Some("a b c d")
    );
    assert_eq!(clean_title(" \n "), None);
    let long = clean_title(&"あ".repeat(500)).unwrap();
    assert_eq!(long.chars().count(), TITLE_LENGTH + 1);
    assert!(long.ends_with('…'));
    assert_eq!(windows_path(r"\\?\M:\work").as_deref(), Some(r"M:\work"));
    assert_eq!(
        windows_path(r"\\?\UNC\server\share\x").as_deref(),
        Some(r"\\server\share\x")
    );
    assert_eq!(windows_path("C:/Users/me").as_deref(), Some(r"C:\Users\me"));
    assert_eq!(windows_path("/home/me"), None);
}

/// Prints how long scanning this PC's own sessions takes, without any titles
/// or paths: `cargo test real_scan_timing -- --ignored --nocapture`.
#[test]
#[ignore = "reads the real session folders"]
fn real_scan_timing() {
    let started = std::time::Instant::now();
    let roots = tab_roots();
    println!("tab environment and PATH lookups: {:?}", started.elapsed());
    let mut scanner = Scanner::default();
    let started = std::time::Instant::now();
    let cold = scanner.scan(&roots);
    let cold_time = started.elapsed();
    let reads = scanner.reads;
    let mut warm_times = Vec::new();
    for _ in 0..5 {
        let started = std::time::Instant::now();
        let warm = scanner.scan(&roots);
        warm_times.push(started.elapsed());
        assert_eq!(warm.len(), cold.len());
    }
    let count = |tool| cold.iter().filter(|session| session.tool == tool).count();
    println!(
        "tools found: {:?}",
        [Tool::Claude, Tool::Codex, Tool::Agy, Tool::OpenCode].map(|tool| (
            tool.program(),
            match tool {
                Tool::Claude => roots.claude.is_some(),
                Tool::Codex => roots.codex.is_some(),
                Tool::Agy => roots.agy.is_some(),
                Tool::OpenCode => roots.opencode.is_some(),
            }
        ))
    );
    println!(
        "files: claude {} codex {}; listed: claude {} codex {} agy {} opencode {}; cold {:?} ({reads} reads); warm {:?} ({} reads)",
        scanner.claude.len(),
        scanner.codex.len(),
        count(Tool::Claude),
        count(Tool::Codex),
        count(Tool::Agy),
        count(Tool::OpenCode),
        cold_time,
        warm_times,
        scanner.reads - reads,
    );
    // Each tool alone, cold and warm, with a fresh scanner.
    for tool in [Tool::Claude, Tool::Codex, Tool::Agy, Tool::OpenCode] {
        let only = roots.clone().installed(|other| other == tool);
        let mut scanner = Scanner::default();
        let started = std::time::Instant::now();
        let listed = scanner.scan(&only).len();
        let cold = started.elapsed();
        let started = std::time::Instant::now();
        scanner.scan(&only);
        let warm = started.elapsed();
        println!(
            "{}: listed {listed}; cold {cold:?}; warm {warm:?}",
            tool.program()
        );
    }
    let started = std::time::Instant::now();
    let _ = tab_roots();
    println!("tab environment (cached): {:?}", started.elapsed());
}
