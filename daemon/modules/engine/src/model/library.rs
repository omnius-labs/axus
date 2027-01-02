/// A configured directory files may be published from. Its path stays inside the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    /// Stays the same while the path remains configured.
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub name: String,
    pub kind: LibraryEntryKind,
    pub size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryEntryKind {
    File,
    Directory,
}
