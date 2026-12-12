//! Read access to a raw collection produced by `oldos/collect.sh`.
//!
//! Every accessor is total: a missing file simply means the target did not
//! have (or could not read) that piece of information.

use std::path::PathBuf;

pub struct Raw {
    root: PathBuf,
}

impl Raw {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn bytes(&self, rel: &str) -> Option<Vec<u8>> {
        std::fs::read(self.root.join(rel)).ok()
    }

    pub fn text(&self, rel: &str) -> Option<String> {
        self.bytes(rel)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// First line, trimmed; `None` when missing or empty.
    pub fn line(&self, rel: &str) -> Option<String> {
        let text = self.text(rel)?;
        let line = text.lines().next()?.trim();
        (!line.is_empty()).then(|| line.to_owned())
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }

    /// Sorted entry names of a directory.
    pub fn entries(&self, rel: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(rel))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}
