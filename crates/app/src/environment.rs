//! One draft at a time, loaded on demand. Only Save changes the next launch.

use slatty_core::environment::{self, Variable};

use crate::{App, Message, err, task::Task};

/// Scroll target for a newly added row.
pub const LIST: &str = "launch-variables";

/// The editor owns its scope until closed, even if the page underneath changes.
#[derive(Default)]
pub struct Editor {
    pub game: Option<String>,
    pub defaults: Vec<Variable>,
    pub rows: Vec<Variable>,
    original: Vec<Variable>,
    pub busy: bool,
    pub error: Option<String>,
    pub loaded: bool,
}

/// Edits never leave the draft until the database accepts the whole list.
#[derive(Debug, Clone)]
pub enum Edit {
    Open(Option<String>),
    Loaded(Result<(Vec<Variable>, Vec<Variable>), String>),
    Add,
    Override(usize),
    Name(usize, String),
    Value(usize, String),
    Toggle(usize, bool),
    Remove(usize),
    Cancel,
    Save,
    Saved(Result<(), String>),
}

impl Editor {
    /// Whether this global variable still applies to the game.
    pub fn inherits(&self, variable: &Variable) -> bool {
        variable.enabled && !self.rows.iter().any(|row| row.overrides(variable))
    }

    fn change(&mut self, edit: Edit) {
        self.error = None;
        match edit {
            Edit::Add if self.rows.len() < environment::MAX_VARIABLES => {
                self.rows.push(Variable {
                    name: String::new(),
                    value: String::new(),
                    enabled: true,
                });
            }
            Edit::Override(i) if self.rows.len() < environment::MAX_VARIABLES => {
                if let Some(row) = self.defaults.get(i).filter(|r| self.inherits(r)) {
                    self.rows.push(row.clone());
                }
            }
            Edit::Name(i, name) if i < self.rows.len() => self.rows[i].name = name,
            Edit::Value(i, value) if i < self.rows.len() => self.rows[i].value = value,
            Edit::Toggle(i, on) if i < self.rows.len() => self.rows[i].enabled = on,
            Edit::Remove(i) if i < self.rows.len() => {
                self.rows.remove(i);
            }
            _ => {}
        }
    }
}

impl App {
    pub(crate) fn update_environment(&mut self, edit: Edit) -> Task<Message> {
        let Some(core) = &self.core else {
            return Task::none();
        };
        if let Edit::Open(game) = edit {
            if self.environment.is_some()
                || game
                    .as_ref()
                    .is_some_and(|id| !self.installs.contains_key(id))
            {
                return Task::none();
            }
            self.environment = Some(Editor {
                game: game.clone(),
                busy: true,
                ..Editor::default()
            });
            let db = core.db.clone();
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || -> slatty_core::Result<_> {
                        let rows = environment::load(&db, game.as_deref())?;
                        let defaults = if game.is_some() {
                            environment::load(&db, None)?
                        } else {
                            Vec::new()
                        };
                        Ok((rows, defaults))
                    })
                    .await
                    .map_err(err)?
                    .map_err(err)
                },
                |result| Message::Environment(Edit::Loaded(result)),
            );
        }
        let Some(editor) = &mut self.environment else {
            return Task::none();
        };
        match edit {
            Edit::Loaded(result) if editor.busy && !editor.loaded => {
                editor.busy = false;
                match result {
                    Ok((rows, defaults)) => {
                        editor.original = rows.clone();
                        editor.rows = rows;
                        editor.defaults = defaults;
                        editor.loaded = true;
                    }
                    Err(error) => editor.error = Some(error),
                }
            }
            Edit::Saved(result) if editor.busy && editor.loaded => match result {
                Ok(()) => self.environment = None,
                Err(error) => {
                    editor.busy = false;
                    editor.error = Some(error);
                }
            },
            _ if editor.busy => {}
            Edit::Cancel => self.environment = None,
            _ if !editor.loaded => {}
            Edit::Save => {
                if let Err(error) = environment::validate(&editor.rows) {
                    editor.error = Some(error.to_string());
                    return Task::none();
                }
                editor.busy = true;
                editor.error = None;
                let db = core.db.clone();
                let game = editor.game.clone();
                let original = editor.original.clone();
                let rows = editor.rows.clone();
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            environment::save(&db, game.as_deref(), &original, rows)
                        })
                        .await
                        .map_err(err)?
                        .map_err(err)
                    },
                    |result| Message::Environment(Edit::Saved(result)),
                );
            }
            _ => {
                let before = editor.rows.len();
                editor.change(edit);
                if editor.rows.len() > before {
                    return Task::effect(crate::task::Effect::SnapToEnd(LIST));
                }
            }
        }
        Task::none()
    }
}
