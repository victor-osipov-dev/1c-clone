//! Project management for the configurator: open/create/save a configuration
//! project and keep the list of recent projects.
//!
//! A [`Project`] wraps a [`ConfigModel`] together with its file path and the
//! text it was last saved as, so unsaved edits are detected by comparing the
//! serialized project. [`RecentProjects`] keeps an ordered, de-duplicated list
//! of recently opened project files and can persist it to a small text file.

use super::ConfigModel;
use std::fmt;
use std::path::{Path, PathBuf};

/// Error produced while opening, saving or reverting a project.
///
/// `line` is 1-based when the underlying model error reports a source line,
/// and 0 for I/O errors or errors without a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectError {
    pub line: usize,
    pub message: String,
}

impl ProjectError {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// Builds an error from a model error string such as
    /// `"line 3: unknown keyword 'x'"`, extracting the line when present.
    pub fn from_model_message(message: impl Into<String>) -> Self {
        let message = message.into();
        if let Some(rest) = message.strip_prefix("line ") {
            if let Some((number, tail)) = rest.split_once(':') {
                if let Ok(line) = number.trim().parse::<usize>() {
                    return Self::new(line, tail.trim_start());
                }
            }
        }
        Self::new(0, message)
    }
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "line {}: {}", self.line, self.message)
        }
    }
}

impl std::error::Error for ProjectError {}

/// An open configuration project.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    path: Option<PathBuf>,
    model: ConfigModel,
    saved_text: String,
}

impl Project {
    /// Creates an in-memory project (no path yet) that is not dirty.
    pub fn new(model: ConfigModel) -> Self {
        let saved_text = model.save_to_str();
        Self {
            path: None,
            model,
            saved_text,
        }
    }

    /// Opens and validates a project file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ProjectError> {
        let path = path.as_ref().to_path_buf();
        let model =
            ConfigModel::load_from_file(&path).map_err(ProjectError::from_model_message)?;
        let saved_text = model.save_to_str();
        Ok(Self {
            path: Some(path),
            model,
            saved_text,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn model(&self) -> &ConfigModel {
        &self.model
    }

    /// Mutable access to the model; any change makes the project dirty.
    pub fn model_mut(&mut self) -> &mut ConfigModel {
        &mut self.model
    }

    /// `true` when the model differs from the last saved text.
    pub fn is_dirty(&self) -> bool {
        self.model.save_to_str() != self.saved_text
    }

    /// Saves to the current path. Fails if the project was never saved.
    pub fn save(&mut self) -> Result<(), ProjectError> {
        let Some(path) = self.path.clone() else {
            return Err(ProjectError::new(
                0,
                "project has no path yet: use save_as",
            ));
        };
        self.write_to(&path)?;
        self.saved_text = self.model.save_to_str();
        Ok(())
    }

    /// Saves the project to `path`, remembering it.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<(), ProjectError> {
        let path = path.as_ref().to_path_buf();
        self.write_to(&path)?;
        self.saved_text = self.model.save_to_str();
        self.path = Some(path);
        Ok(())
    }

    fn write_to(&self, path: &Path) -> Result<(), ProjectError> {
        self.model.save_to_file(path).map_err(|e| {
            ProjectError::new(0, format!("failed to write `{}`: {}", path.display(), e))
        })
    }

    /// Discards unsaved edits by reloading from disk (or from the last saved
    /// text for projects that were never saved).
    pub fn revert(&mut self) -> Result<(), ProjectError> {
        match &self.path {
            Some(path) => {
                self.model = ConfigModel::load_from_file(path)
                    .map_err(ProjectError::from_model_message)?;
                self.saved_text = self.model.save_to_str();
            }
            None => {
                self.model = ConfigModel::load_from_str(&self.saved_text)
                    .map_err(ProjectError::from_model_message)?;
            }
        }
        Ok(())
    }

    /// Short name shown in the title bar: the configuration name, or the file
    /// stem when the configuration has no name yet.
    pub fn display_name(&self) -> String {
        if !self.model.name.trim().is_empty() {
            return self.model.name.clone();
        }
        match &self.path {
            Some(path) => path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Без имени".to_string()),
            None => "Без имени".to_string(),
        }
    }

    /// Window title, marked with `*` when there are unsaved changes.
    pub fn title(&self) -> String {
        let marker = if self.is_dirty() { "*" } else { "" };
        format!("{}{} - Конфигуратор", marker, self.display_name())
    }
}

/// Ordered list of recently opened project files (most recent first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentProjects {
    entries: Vec<PathBuf>,
    capacity: usize,
}

impl RecentProjects {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Vec::new(),
            capacity,
        }
    }

    /// Loads the list from a text file (one path per line). A missing file is
    /// an empty list; empty lines are skipped.
    pub fn load(path: impl AsRef<Path>, capacity: usize) -> Self {
        let mut list = Self::new(capacity);
        let Ok(text) = std::fs::read_to_string(path) else {
            return list;
        };
        for line in text.lines() {
            let line = line.trim();
            if !line.is_empty() {
                list.touch(PathBuf::from(line));
            }
        }
        // `touch` puts each new entry first, so reverse to restore file order.
        list.entries.reverse();
        list
    }

    /// Persists the list (one path per line).
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), std::io::Error> {
        let mut text = String::new();
        for entry in &self.entries {
            text.push_str(&entry.to_string_lossy());
            text.push('\n');
        }
        std::fs::write(path, text)
    }

    /// Moves `path` to the front, de-duplicating case-insensitively and
    /// dropping the oldest entries beyond capacity.
    pub fn touch(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        let key = path_key(&path);
        self.entries.retain(|e| path_key(e) != key);
        self.entries.insert(0, path);
        self.entries.truncate(self.capacity);
    }

    pub fn remove(&mut self, path: impl AsRef<Path>) {
        let key = path_key(path.as_ref());
        self.entries.retain(|e| path_key(e) != key);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn temp_path(extension: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "clone1c_project_mgmt_{}_{}.{}",
            std::process::id(),
            n,
            extension
        ))
    }

    fn sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Клон 1С", "Клон 1С");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
    }

    #[test]
    fn new_project_is_clean_and_titles_follow_edits() {
        let mut project = Project::new(sample_model());
        assert!(project.path().is_none());
        assert!(!project.is_dirty());
        assert_eq!(project.display_name(), "Клон 1С");
        assert_eq!(project.title(), "Клон 1С - Конфигуратор");

        project.model_mut().name = "Клон 1С (копия)".into();
        assert!(project.is_dirty());
        assert_eq!(project.title(), "*Клон 1С (копия) - Конфигуратор");

        project.revert().expect("revert in-memory project");
        assert!(!project.is_dirty());
        assert_eq!(project.model().name, "Клон 1С");

        let err = project.save().unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("no path"), "{}", err.message);
    }

    #[test]
    fn save_as_open_and_reload() {
        let path = temp_path("1cproj");
        let _ = std::fs::remove_file(&path);

        let mut project = Project::new(ConfigModel::new("Проект клиента", ""));
        project.save_as(&path).expect("save as");
        assert_eq!(project.path(), Some(path.as_path()));
        assert!(!project.is_dirty());
        assert!(path.exists());

        let mut opened = Project::open(&path).expect("open saved project");
        assert_eq!(opened, project);
        assert_eq!(opened.model().name, "Проект клиента");
        assert_eq!(opened.title(), "Проект клиента - Конфигуратор");
        assert_eq!(opened.display_name(), "Проект клиента");

        opened
            .model_mut()
            .add_catalog("Валюты", "Валюты")
            .expect("add catalog");
        assert!(opened.is_dirty());
        opened.save().expect("save");
        assert!(!opened.is_dirty());

        let reopened = Project::open(&path).expect("reopen");
        assert!(reopened.model().catalog("Валюты").is_some());

        opened.model_mut().synonym = "изменено".into();
        assert!(opened.is_dirty());
        opened.revert().expect("revert from disk");
        assert_eq!(opened.model().synonym, "");
        assert!(!opened.is_dirty());

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn open_reports_file_errors_and_parse_errors() {
        let missing = temp_path("1cproj");
        let _ = std::fs::remove_file(&missing);
        let err = Project::open(&missing).unwrap_err();
        assert_eq!(err.line, 0);
        assert!(!err.message.is_empty());
        assert!(!err.to_string().starts_with("line "));

        let bad = temp_path("1cproj");
        std::fs::write(&bad, "clone1c-config 1\ncatalog А\n  type string\n").unwrap();
        let err = Project::open(&bad).unwrap_err();
        assert_eq!(err.line, 3);
        assert_eq!(err.to_string(), "line 3: 'type' is only allowed inside an attribute");
        std::fs::remove_file(&bad).ok();
    }

    #[test]
    fn recent_projects_deduplicate_and_persist() {
        let mut recent = RecentProjects::new(3);
        assert!(recent.is_empty());
        recent.touch("a.1cproj");
        recent.touch("b.1cproj");
        recent.touch("c.1cproj");
        // Case-insensitive duplicate moves to the front instead of repeating.
        recent.touch("B.1CPROJ");
        assert_eq!(
            recent.entries(),
            &[
                PathBuf::from("B.1CPROJ"),
                PathBuf::from("c.1cproj"),
                PathBuf::from("a.1cproj"),
            ]
        );
        recent.touch("d.1cproj");
        assert_eq!(recent.entries().len(), 3);
        assert_eq!(recent.entries()[0], PathBuf::from("d.1cproj"));
        assert!(!recent.entries().contains(&PathBuf::from("a.1cproj")));

        recent.remove("c.1cproj");
        assert!(!recent.entries().contains(&PathBuf::from("c.1cproj")));

        let path = temp_path("recent");
        recent.save(&path).expect("save recent list");
        let loaded = RecentProjects::load(&path, 3);
        assert_eq!(loaded, recent);
        std::fs::remove_file(&path).ok();

        let loaded = RecentProjects::load(temp_path("missing"), 5);
        assert!(loaded.is_empty());
        assert_eq!(loaded.capacity(), 5);
    }
}
