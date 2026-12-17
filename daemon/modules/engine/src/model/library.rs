/// A configured directory a publication may read from, as a client sees it. The host path stays inside the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryRoot {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryEntryKind {
    File,
    Directory,
}

/// One child of a directory under a Library root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryEntry {
    pub name: String,
    pub kind: LibraryEntryKind,
    pub size: i64,
}
