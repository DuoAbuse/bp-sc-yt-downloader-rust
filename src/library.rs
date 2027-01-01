//! Library / archive: what is already on disk.
//! Powers "skip already downloaded" and the dup chip in the plan bar.
#![allow(dead_code)] // stubs wired up in phase 2 (engine runners)

use std::collections::HashSet;
use std::path::Path;

#[derive(Default)]
pub struct Library {
    pub on_disk: HashSet<String>,
}

impl Library {
    /// Foundation scan stub. The real port walks `root` recursively, indexes
    /// audio file stems and matches archive hits the way the pyw `_archive`
    /// does (title+artist normalised, duration within tolerance).
    pub fn scan(root: &Path) -> Self {
        let on_disk = HashSet::new();
        let _ = root;
        // TODO(port): recursive walk + stem indexing.
        Self { on_disk }
    }

    pub fn has(&self, title: &str) -> bool {
        self.on_disk.contains(title)
    }
}