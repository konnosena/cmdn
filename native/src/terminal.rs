use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};

use portable_pty::{ChildKiller, CommandBuilder, PtySize, native_pty_system};
use tauri::{
    State,
    ipc::{Channel, InvokeResponseBody},
};

use crate::Workspace;

enum Input {
    Write(String),
    Resize(PtySize),
    Stop,
}

struct Session {
    id: u32,
    input: mpsc::Sender<Input>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

impl Session {
    fn stop(mut self) {
        let _ = self.killer.kill();
        let _ = self.input.send(Input::Stop);
    }
}

#[derive(Clone, Default)]
pub struct Terminals(Arc<Mutex<HashMap<String, Session>>>);

impl Terminals {
    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    pub fn close_all(&self) {
        let sessions = std::mem::take(&mut *self.0.lock().unwrap());
        for session in sessions.into_values() {
            session.stop();
        }
    }

    fn close(&self, id: &str) {
        let session = self.0.lock().unwrap().remove(id);
        if let Some(session) = session {
            session.stop();
        }
    }

    fn input(&self, id: &str, input: Input) {
        if let Some(session) = self.0.lock().unwrap().get(id) {
            let _ = session.input.send(input);
        }
    }

    fn start(
        self,
        id: String,
        directory: PathBuf,
        system: PathBuf,
        size: PtySize,
        output: Channel,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pair = native_pty_system().openpty(size)?;
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let mut child = pair.slave.spawn_command(cmd(&system, &directory))?;
        drop(pair.slave);

        let (input, commands) = mpsc::channel();
        let pid = child.process_id().ok_or("Missing cmd process ID")?;
        let session = Session {
            id: pid,
            input,
            killer: child.clone_killer(),
        };
        {
            let mut sessions = self.0.lock().unwrap();
            if sessions.contains_key(&id) {
                session.stop();
                return Err("Terminal already exists".into());
            }
            sessions.insert(id.clone(), session);
        }

        let data = output.clone();
        let drain = thread::spawn(move || {
            let mut buffer = [0; 8193];
            while let Ok(length) = reader.read(&mut buffer[1..]) {
                if length == 0 {
                    break;
                }
                // Keep draining on disconnect so ConPTY can shut down without a blocked write.
                let _ = data.send(InvokeResponseBody::Raw(buffer[..length + 1].to_vec()));
            }
        });
        thread::spawn(move || {
            for command in commands {
                match command {
                    Input::Write(text) => {
                        let _ = writer.write_all(text.as_bytes());
                    }
                    Input::Resize(size) => {
                        let _ = pair.master.resize(size);
                    }
                    Input::Stop => break,
                }
            }
            drop(writer);
            drop(pair.master);
        });
        thread::spawn(move || {
            let code = child.wait().map(|status| status.exit_code()).unwrap_or(1);
            let exited = {
                let mut sessions = self.0.lock().unwrap();
                let current = sessions.get(&id).is_some_and(|session| session.id == pid);
                if current {
                    if let Some(session) = sessions.remove(&id) {
                        let _ = session.input.send(Input::Stop);
                    }
                }
                current
            };
            let _ = drain.join();
            if exited {
                let mut message = vec![1];
                message.extend(code.to_le_bytes());
                let _ = output.send(InvokeResponseBody::Raw(message));
            }
        });
        Ok(())
    }
}

fn cmd(system: &Path, directory: &Path) -> CommandBuilder {
    let mut command = CommandBuilder::new(system.join("cmd.exe"));
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    if directory.to_string_lossy().starts_with(r"\\") {
        // CMD requires a temporary drive mapping for a UNC working directory.
        command.cwd(system);
        command.env(
            "CMDN_START_DIRECTORY",
            format!("\"{}\"", directory.display()),
        );
        command.args(["/D", "/V:OFF", "/K", "pushd", "%CMDN_START_DIRECTORY%"]);
    } else {
        command.cwd(directory);
    }
    command
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols: cols.clamp(1, i16::MAX as u16),
        rows: rows.clamp(1, i16::MAX as u16),
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[tauri::command]
pub async fn terminal_create(
    state: State<'_, Workspace>,
    id: String,
    directory: PathBuf,
    cols: u16,
    rows: u16,
    output: Channel,
) -> Result<(), String> {
    let terminals = state.terminals.clone();
    let system = state.system.clone();
    tauri::async_runtime::spawn_blocking(move || {
        terminals
            .start(id, directory, system, size(cols, rows), output)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn terminal_write(state: State<'_, Workspace>, id: String, data: String) {
    state.terminals.input(&id, Input::Write(data));
}

#[tauri::command]
pub fn terminal_resize(state: State<'_, Workspace>, id: String, cols: u16, rows: u16) {
    state.terminals.input(&id, Input::Resize(size(cols, rows)));
}

#[tauri::command]
pub fn terminal_close(state: State<'_, Workspace>, id: String) {
    state.terminals.close(&id);
}
